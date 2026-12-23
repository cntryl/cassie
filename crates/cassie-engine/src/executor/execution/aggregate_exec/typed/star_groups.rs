//! GROUP BY over a star join, folded from typed batches into the general
//! aggregate phase's group rows. HAVING, windows, ORDER BY, projection and
//! LIMIT then run unchanged over those rows, so this module decides only
//! which rows form each group and what its aggregates hold.
//!
//! Keys and aggregate inputs are plain columns of the joined relations. A
//! single-key ROLLUP adds the grand-total row, with `GROUPING()` set to 1
//! there and 0 elsewhere, exactly as the general aggregate phase emits it.

use std::mem::size_of;

use super::group_key::{group_bytes, lane_key, supported_key};
use super::star::StarJoin;
use super::{input_supported, State};
use crate::executor::batch::Batch;
use crate::executor::execution::aggregate_exec::collection_json::{AggregateOutput, OutputRow};
use crate::executor::execution::aggregate_exec::group_keys::{self, GroupValues, KeyBuffer};
use crate::executor::execution::aggregate_exec::group_memory::GroupMemory;
use crate::executor::execution::aggregate_exec::{
    aggregate_specs, finish_grouped_output, group_expr_name, AggregateExecutionContext,
    AggregateSpec,
};
use crate::executor::execution::source::SourceExecutionEnv;
use crate::executor::typed_batch::{check_controls, check_lane_controls, Cell, TypedBatch};
use crate::executor::QueryError;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, QuerySource};
use crate::types::semantic::SemanticKey;
use crate::types::semantic_index::KeyedMap;
use crate::types::{ColumnName, Value};
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};

/// One aggregate the group rows carry, in `aggregate_specs` order.
struct Input {
    /// The canonical joined column read, or `None` for `COUNT(*)` and `GROUPING()`.
    column: Option<String>,
    template: State,
    filter: Option<Expr>,
    grouping: bool,
}

/// Each input's column position, and the positions its FILTER selects.
type InputColumns = (Vec<Option<usize>>, Vec<Option<Vec<usize>>>);

struct Group {
    values: Vec<Value>,
    states: Vec<State>,
}

struct Fold<'a> {
    keys: &'a [String],
    inputs: &'a [Input],
    groups: KeyedMap<SemanticKey, Group>,
    /// Every lane's inputs again, for the ROLLUP grand total.
    total: Option<Vec<State>>,
    memory: GroupMemory,
    fixed: usize,
}

/// The group rows of `plan` over its star join, or `None` when the plan is
/// outside the shape. A decline reads no rows.
/// `selected` names the fact rows an index anchor selects, when reading
/// them by key beats a scan of the fact relation.
pub(in crate::executor::execution) fn try_execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    selected: Option<&crate::executor::execution::source::SelectedRows>,
) -> Result<Option<Vec<Batch>>, QueryError> {
    if env.session.is_none()
        || plan.group_by.is_empty()
        || (plan.grouping_subtotal && plan.group_by.len() != 1)
        || !plan.ctes.is_empty()
        || plan.set.is_some()
        || !matches!(plan.source, QuerySource::Join { .. })
    {
        return Ok(None);
    }
    let Some(mut join) = StarJoin::plan(env, plan) else {
        return Ok(None);
    };
    let types = join.types();
    let mut keys = Vec::with_capacity(plan.group_by.len());
    for expr in &plan.group_by {
        let Some(name) = column(&mut join, expr) else {
            return Ok(None);
        };
        if !types
            .fields
            .iter()
            .any(|field| field.name == name && supported_key(&field.data_type))
        {
            return Ok(None);
        }
        keys.push(name);
    }
    let specs = aggregate_specs(plan);
    let mut inputs = Vec::with_capacity(specs.len());
    for spec in &specs {
        let Some(input) = input(env, &mut join, spec, &types, plan) else {
            return Ok(None);
        };
        inputs.push(input);
    }
    if !join.reads_statement_snapshot(env)? {
        return Ok(None);
    }
    check_controls(env.controls)?;
    let mut fold = Fold {
        keys: &keys,
        inputs: &inputs,
        groups: KeyedMap::new(Some(env.controls))?,
        total: plan.grouping_subtotal.then(|| templates(&inputs)),
        memory: GroupMemory::new(env.controls)?,
        fixed: add(
            size_of::<(SemanticKey, Group)>(),
            mul(inputs.len(), size_of::<State>())?,
        )?,
    };
    let pack_cached_facts = allows_cached_fact_packing(plan, &inputs, &types);
    if !join.run(env, selected, pack_cached_facts, &mut |batch| {
        fold.batch(env, batch)
    })? {
        return Ok(None);
    }
    let Fold {
        groups,
        total,
        memory,
        ..
    } = fold;
    let context = AggregateExecutionContext {
        plan,
        params: env.params,
        parameter_type_oids: env.parameter_type_oids,
        search_context: None,
        user_functions: env.user_functions,
        session: env.session,
        controls: env.controls,
        #[cfg(test)]
        after_partition_row: None,
    };
    let grand_total = total
        .map(|states| {
            let values = group_keys::group_values(None, &context)?;
            finish_row(values, states, &specs, &inputs, true, &context)
        })
        .transpose()?;
    let batches = finish_grouped_output(groups, grand_total, env.controls, |group| {
        let mut values = KeyBuffer::<(ColumnName, Value)>::new(&context)?;
        for (expr, value) in plan.group_by.iter().zip(group.values) {
            let name = group_expr_name(expr);
            values
                .memory
                .try_grow(add(name.capacity(), value_clone_bytes(&value)?)?)?;
            values.values.push((name.into(), value));
        }
        finish_row(values, group.states, &specs, &inputs, false, &context)
    })?;
    drop(memory);
    Ok(Some(batches))
}

fn allows_cached_fact_packing(
    plan: &LogicalPlan,
    inputs: &[Input],
    types: &crate::types::Schema,
) -> bool {
    !plan.grouping_subtotal
        && inputs.iter().all(|input| {
            input.filter.is_none()
                && matches!(input.template, State::Count(_) | State::Sum { .. })
                && input.column.as_ref().is_none_or(|name| {
                    types.fields.iter().any(|field| {
                        &field.name == name
                            && matches!(
                                field.data_type,
                                crate::types::DataType::SmallInt
                                    | crate::types::DataType::Int
                                    | crate::types::DataType::BigInt
                            )
                    })
                })
        })
}

impl Fold<'_> {
    /// Each input's column position and its FILTER's selected positions.
    fn input_columns(
        &self,
        env: &SourceExecutionEnv<'_>,
        batch: &TypedBatch,
    ) -> Result<InputColumns, QueryError> {
        let controls = env.controls;
        let mut columns = Vec::with_capacity(self.inputs.len());
        let mut selections = Vec::with_capacity(self.inputs.len());
        for input in self.inputs {
            columns.push(
                input
                    .column
                    .as_deref()
                    .map(|name| batch.column_index(name).ok_or_else(missing_column))
                    .transpose()?,
            );
            selections.push(match input.filter.as_ref() {
                Some(filter) => {
                    let filtered = batch.filter(
                        controls,
                        filter,
                        env.params,
                        env.user_functions,
                        env.session,
                    )?;
                    Some(
                        (0..filtered.len())
                            .map(|lane| filtered.position(lane))
                            .collect::<Result<Vec<_>, _>>()?,
                    )
                }
                None => None,
            });
        }
        Ok((columns, selections))
    }

    fn batch(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        batch: &TypedBatch,
    ) -> Result<(), QueryError> {
        let controls = env.controls;
        let keys = self
            .keys
            .iter()
            .map(|key| batch.column_index(key).ok_or_else(missing_column))
            .collect::<Result<Vec<_>, _>>()?;
        let (columns, selections) = self.input_columns(env, batch)?;
        // A lane whose key columns all read directly is identified by a few
        // numbers, so a group seen earlier in this batch is found without
        // building and hashing its owned key again.
        let key_lanes = keys
            .iter()
            .map(|key| batch.lanes(*key))
            .collect::<Option<Vec<_>>>();
        let input_lanes = columns
            .iter()
            .map(|column| column.and_then(|column| batch.lanes(column)))
            .collect::<Vec<_>>();
        let mut memo = Memo::new(controls, keys.len())?;
        let mut identity = Vec::with_capacity(keys.len());
        for lane in 0..batch.len() {
            check_lane_controls(controls, lane)?;
            let position = batch.position(lane)?;
            identity.clear();
            let remembered = match &key_lanes {
                Some(key_lanes) => key_lanes
                    .iter()
                    .map(|lanes| lanes.identity(position))
                    .try_for_each(|id| id.map(|id| identity.push(id)))
                    .and_then(|()| memo.get(&identity)),
                None => None,
            };
            let slot = if let Some(slot) = remembered {
                slot
            } else {
                let (key, values) = lane_key(&keys, batch, lane)?;
                let slot = if let Some(slot) = self.groups.position(&key) {
                    slot
                } else {
                    self.memory.add(group_bytes(&key, &values, self.fixed)?)?;
                    self.groups.insert(
                        key,
                        Group {
                            values,
                            states: templates(self.inputs),
                        },
                    )?;
                    self.groups.len() - 1
                };
                if identity.len() == keys.len() {
                    memo.remember(&identity, slot)?;
                }
                slot
            };
            let group = self
                .groups
                .record_mut(slot)
                .ok_or_else(|| QueryError::General("typed group position is missing".to_owned()))?;
            for (index, input) in self.inputs.iter().enumerate() {
                if input.grouping
                    || selections[index]
                        .as_ref()
                        .is_some_and(|positions| positions.binary_search(&position).is_err())
                {
                    continue;
                }
                let cell = match (&input_lanes[index], columns[index]) {
                    (Some(lanes), _) => lanes.cell(position)?,
                    (None, Some(column)) => batch.cell(column, lane)?,
                    (None, None) => Cell::Integer(1),
                };
                group.states[index].update(cell)?;
                if let Some(total) = self.total.as_mut() {
                    total[index].update(cell)?;
                }
            }
            controls.aggregate_input_retained()?;
        }
        Ok(())
    }
}

/// Groups found earlier in one batch, by lane identity.
pub(super) struct Memo {
    slots: std::collections::HashMap<Box<[u64]>, usize, foldhash::fast::RandomState>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
    entry_bytes: usize,
}

impl Memo {
    /// Most identities remembered per batch; a batch with more distinct
    /// groups falls back to the owned key for the rest.
    pub(super) const LIMIT: usize = 1_024;

    pub(super) fn new(
        controls: &cassie_runtime::controls::QueryExecutionControls,
        keys: usize,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            slots: std::collections::HashMap::default(),
            memory: controls.reserve_query_memory(0)?,
            entry_bytes: add(mul(keys, size_of::<u64>())?, 64)?,
        })
    }

    pub(super) fn get(&self, identity: &[u64]) -> Option<usize> {
        self.slots.get(identity).copied()
    }

    pub(super) fn remember(&mut self, identity: &[u64], slot: usize) -> Result<(), QueryError> {
        if self.slots.len() < Self::LIMIT {
            self.memory.try_grow(self.entry_bytes)?;
            self.slots.insert(identity.into(), slot);
        }
        Ok(())
    }
}

fn templates(inputs: &[Input]) -> Vec<State> {
    inputs
        .iter()
        .map(|input| input.template.empty_partial())
        .collect()
}

fn finish_row(
    values: GroupValues,
    states: Vec<State>,
    specs: &[AggregateSpec],
    inputs: &[Input],
    grand_total: bool,
    context: &AggregateExecutionContext<'_>,
) -> Result<crate::executor::batch::BatchRow, QueryError> {
    let mut output = OutputRow::new_owned(values, context.controls)?;
    for ((spec, state), input) in specs.iter().zip(states).zip(inputs) {
        check_controls(context.controls)?;
        let value = if input.grouping {
            Value::Int64(i64::from(grand_total))
        } else {
            state.finish()?
        };
        output.append(AggregateOutput::from_value(value), &spec.output_names)?;
    }
    output.finish_owned()
}

/// The canonical joined column a plain column reference names.
fn column(join: &mut StarJoin<'_>, expr: &Expr) -> Option<String> {
    let Expr::Column(_) = expr else {
        return None;
    };
    match join.canonical(expr)?.0 {
        Expr::Column(name) => Some(name),
        _ => None,
    }
}

fn input(
    env: &SourceExecutionEnv<'_>,
    join: &mut StarJoin<'_>,
    spec: &AggregateSpec,
    types: &crate::types::Schema,
    plan: &LogicalPlan,
) -> Option<Input> {
    let function = &spec.function;
    if function.name.eq_ignore_ascii_case("grouping") {
        // GROUPING over the single ROLLUP key: 1 on the grand total, else 0.
        let [argument] = function.args.as_slice() else {
            return None;
        };
        let names_key = plan
            .group_by
            .iter()
            .any(|key| group_expr_name(key) == group_expr_name(argument));
        return (plan.grouping_subtotal && names_key).then_some(Input {
            column: None,
            template: State::Count(0),
            filter: None,
            grouping: true,
        });
    }
    if function.is_distinct() || !function.order_by.is_empty() {
        return None;
    }
    let template = State::new(&function.name)?;
    let filter = match function.filter.as_deref() {
        Some(filter) => Some(join.canonical(filter)?.0),
        None => None,
    };
    let [argument] = function.args.as_slice() else {
        return None;
    };
    let column = if matches!(argument, Expr::Column(name) if name == "*") {
        if !matches!(template, State::Count(_)) {
            return None;
        }
        None
    } else {
        let name = self::column(join, argument)?;
        let data_type = crate::sql::binder::infer_expr_type(
            &Expr::Column(name.clone()),
            types,
            env.user_functions,
            env.parameter_type_oids,
        )?;
        if !input_supported(&template, &data_type) {
            return None;
        }
        Some(name)
    };
    Some(Input {
        column,
        template,
        filter,
        grouping: false,
    })
}

fn missing_column() -> QueryError {
    QueryError::General("typed star group column is missing from its batch".to_owned())
}

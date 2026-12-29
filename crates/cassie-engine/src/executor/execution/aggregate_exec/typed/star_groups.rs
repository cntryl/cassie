//! GROUP BY over a star join, folded from typed batches into the general
//! aggregate phase's group rows. HAVING, windows, ORDER BY, projection and
//! LIMIT then run unchanged over those rows, so this module decides only
//! which rows form each group and what its aggregates hold.
//!
//! Keys are plain columns. Integer conditional sums also consume a projected
//! expression over the joined batch. A single-key ROLLUP adds the
//! grand-total row, with `GROUPING()` set to 1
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
use crate::sql::ast::{Expr, QuerySource, SelectItem};
use crate::types::semantic::SemanticKey;
use crate::types::semantic_index::KeyedMap;
use crate::types::{ColumnName, Value};
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};

#[cfg(test)]
mod memo_tests;
#[cfg(test)]
mod partial_tests;
#[cfg(any(test, feature = "replay-benchmark-observation"))]
mod partials;

/// One aggregate the group rows carry, in `aggregate_specs` order.
struct Input {
    /// The canonical joined column read directly, when available.
    column: Option<String>,
    expression: Option<SelectItem>,
    template: State,
    filter: Option<Expr>,
    grouping: bool,
}

/// Computed inputs have their own logical lane order. Direct inputs read the
/// source's physical positions, which may already have a selection applied.
struct InputColumn<'a> {
    column: Option<usize>,
    lanes: Option<crate::executor::typed_batch::Lanes<'a>>,
    computed: Option<TypedBatch>,
    selected: Option<Vec<usize>>,
}

struct Group {
    values: Vec<Value>,
    states: Vec<State>,
}

struct Fold<'a> {
    keys: &'a [String],
    inputs: &'a [Input],
    prepare: bool,
    programs: Vec<Option<crate::executor::typed_batch::Program<'a>>>,
    program_memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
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
    let distinct = plan.group_by.is_empty();
    let mut input_memory = env.controls.reserve_query_memory(0)?;
    let terminal_keys;
    let key_expressions = if distinct {
        let Some(expressions) = distinct_keys(plan, &mut input_memory)? else {
            return Ok(None);
        };
        terminal_keys = expressions;
        terminal_keys.as_slice()
    } else {
        plan.group_by.as_slice()
    };
    let types = join.types();
    let Some(keys) = key_columns(&mut join, key_expressions, &types, distinct) else {
        return Ok(None);
    };
    let specs = aggregate_specs(plan);
    input_memory.try_grow(mul(specs.len(), size_of::<Input>())?)?;
    let mut inputs = Vec::with_capacity(specs.len());
    for spec in &specs {
        let Some(input) = input(env, &mut join, spec, &types, plan, &mut input_memory)? else {
            return Ok(None);
        };
        inputs.push(input);
    }
    if !join.reads_statement_snapshot(env)? {
        return Ok(None);
    }
    check_controls(env.controls)?;
    let pull = join.grouped_pull(selected);
    let mut fold = Fold::new(env, &keys, &inputs, plan.grouping_subtotal, pull)?;
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    let candidate = if !distinct && selected.is_none() {
        partials::Candidate::prepare(env, &join, &fold)?
    } else {
        None
    };
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    let replayed = if let Some(candidate) = &candidate {
        candidate.replay(env, &mut fold)?
    } else {
        None
    };
    #[cfg(not(any(test, feature = "replay-benchmark-observation")))]
    let replayed = None;
    let joined_rows = if let Some(rows) = replayed {
        rows
    } else {
        let pack = allows_cached_fact_packing(plan, &inputs, &types);
        let Some(rows) = fold.run(env, &join, selected, plan, pack, pull)? else {
            return Ok(None);
        };
        rows
    };
    let groups = fold.groups.len();
    let group_bytes = fold.memory.bytes();
    #[cfg(test)]
    let compiled = fold.programs.iter().flatten().count();
    let finish = |fold| finish_groups(fold, env, plan, key_expressions, &specs);
    #[cfg(any(test, feature = "replay-benchmark-observation"))]
    let batches = match candidate {
        Some(candidate) => candidate.finish(env, fold, finish)?,
        None => finish(fold)?,
    };
    #[cfg(not(any(test, feature = "replay-benchmark-observation")))]
    let batches = finish(fold)?;
    #[cfg(test)]
    super::star::pull::complete(groups, group_bytes, compiled);
    if !distinct {
        env.controls
            .statement_work()
            .record_grouped_star(joined_rows, groups, group_bytes);
    }
    Ok(Some(batches))
}

fn key_columns(
    join: &mut StarJoin,
    key_expressions: &[Expr],
    types: &crate::types::Schema,
    distinct: bool,
) -> Option<Vec<String>> {
    let mut keys = Vec::with_capacity(key_expressions.len());
    for expr in key_expressions {
        let name = column(join, expr)?;
        if distinct && !join.terminal_column(&name) {
            return None;
        }
        if !types
            .fields
            .iter()
            .any(|field| field.name == name && supported_key(&field.data_type))
        {
            return None;
        }
        keys.push(name);
    }
    Some(keys)
}

fn finish_groups(
    fold: Fold<'_>,
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    key_expressions: &[Expr],
    specs: &[AggregateSpec],
) -> Result<Vec<Batch>, QueryError> {
    let Fold {
        groups,
        total,
        memory,
        inputs,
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
            finish_row(values, states, specs, inputs, true, &context)
        })
        .transpose()?;
    let batches = finish_grouped_output(groups, grand_total, env.controls, |group| {
        let mut values = KeyBuffer::<(ColumnName, Value)>::new(&context)?;
        for (expr, value) in key_expressions.iter().zip(group.values) {
            let name = group_expr_name(expr);
            values
                .memory
                .try_grow(add(name.capacity(), value_clone_bytes(&value)?)?)?;
            values.values.push((name.into(), value));
        }
        finish_row(values, group.states, specs, inputs, false, &context)
    })?;
    drop(memory);
    Ok(batches)
}

/// Only the final relation's stored values can be observed by this DISTINCT.
/// Keep filters and computed outputs on the ordinary path, where intermediate
/// rows can still be observed by an expression or by an indexed traversal.
fn distinct_keys(
    plan: &LogicalPlan,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<Option<Vec<Expr>>, QueryError> {
    if !plan.distinct
        || !plan.distinct_on.is_empty()
        || plan.filter.is_some()
        || plan.having.is_some()
        || plan.grouping_subtotal
        || plan.projection.is_empty()
        || !plan
            .order
            .iter()
            .all(|order| matches!(order.expr, Expr::Column(_) | Expr::IntegerLiteral(_)))
    {
        return Ok(None);
    }
    memory.try_grow(mul(plan.projection.len(), size_of::<Expr>())?)?;
    let mut keys = Vec::with_capacity(plan.projection.len());
    for item in &plan.projection {
        let (SelectItem::Column { name, .. }
        | SelectItem::Expr {
            expr: Expr::Column(name),
            ..
        }) = item
        else {
            return Ok(None);
        };
        memory.try_grow(name.len())?;
        keys.push(Expr::Column(name.clone()));
    }
    Ok(Some(keys))
}

fn allows_cached_fact_packing(
    plan: &LogicalPlan,
    inputs: &[Input],
    types: &crate::types::Schema,
) -> bool {
    !plan.grouping_subtotal
        && inputs.iter().all(|input| {
            input.expression.is_none()
                && input.filter.is_none()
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

impl<'a> Fold<'a> {
    fn new(
        env: &SourceExecutionEnv<'_>,
        keys: &'a [String],
        inputs: &'a [Input],
        subtotal: bool,
        pull: bool,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            keys,
            inputs,
            prepare: pull && inputs.iter().any(|input| input.expression.is_some()),
            programs: Vec::new(),
            program_memory: None,
            groups: KeyedMap::new(Some(env.controls))?,
            total: subtotal.then(|| templates(inputs)),
            memory: GroupMemory::new(env.controls)?,
            fixed: add(
                size_of::<(SemanticKey, Group)>(),
                mul(inputs.len(), size_of::<State>())?,
            )?,
        })
    }
}

impl Fold<'_> {
    fn run(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        join: &StarJoin,
        selected: Option<&crate::executor::execution::source::SelectedRows>,
        plan: &LogicalPlan,
        pack: bool,
        pull: bool,
    ) -> Result<Option<usize>, QueryError> {
        let mut rows = 0_usize;
        let mut consume = |batch: &TypedBatch| {
            self.batch(env, batch)?;
            rows = rows.saturating_add(batch.len());
            Ok(())
        };
        let executed = if plan.group_by.is_empty() {
            join.run_distinct(env, &mut consume)?
        } else {
            join.run(env, selected, pack, pull, &mut consume)?
        };
        Ok(executed.then_some(rows))
    }

    /// Each input's column position and its FILTER's selected positions.
    fn input_columns<'a>(
        &self,
        env: &SourceExecutionEnv<'_>,
        batch: &'a TypedBatch,
    ) -> Result<Vec<InputColumn<'a>>, QueryError> {
        let controls = env.controls;
        let mut columns = Vec::with_capacity(self.inputs.len());
        for input in self.inputs {
            let column = input
                .column
                .as_deref()
                .map(|name| batch.column_index(name).ok_or_else(missing_column))
                .transpose()?;
            let computed = input
                .expression
                .as_ref()
                .map(|item| {
                    if let Some(program) = self.programs.get(columns.len()).and_then(Option::as_ref)
                    {
                        return program.project(
                            batch,
                            controls,
                            env.params,
                            env.user_functions,
                            env.session,
                        );
                    }
                    batch.project(
                        controls,
                        std::slice::from_ref(item),
                        env.params,
                        env.user_functions,
                        env.session,
                    )
                })
                .transpose()?;
            let selected = match input.filter.as_ref() {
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
            };
            columns.push(InputColumn {
                column,
                lanes: column.and_then(|index| batch.lanes(index)),
                computed,
                selected,
            });
        }
        Ok(columns)
    }

    /// Optional preparation is attempted before the first group consumes any
    /// input. A small budget can keep the original per-batch projection.
    fn prepare_expressions(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        batch: &TypedBatch,
    ) -> Result<(), QueryError> {
        use crate::executor::typed_batch::Program;

        let controls = env.controls;
        let bytes = mul(self.inputs.len(), size_of::<Option<Program<'_>>>())?;
        let Ok(memory) = controls.reserve_query_memory(bytes) else {
            return Ok(());
        };
        let mut programs = Vec::with_capacity(self.inputs.len());
        for input in self.inputs {
            let Some(SelectItem::Expr { expr, .. }) = input.expression.as_ref() else {
                programs.push(None);
                continue;
            };
            match Program::compile(batch, controls, expr, env.params) {
                Ok(program) => programs.push(Some(program)),
                Err(QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(_))) => {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
        self.program_memory = Some(memory);
        self.programs = programs;
        Ok(())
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
        let _column_memory =
            controls.reserve_query_memory(mul(self.inputs.len(), size_of::<InputColumn<'_>>())?)?;
        if self.prepare && self.program_memory.is_none() {
            self.prepare = false;
            self.prepare_expressions(env, batch)?;
        }
        let columns = self.input_columns(env, batch)?;
        // A lane whose key columns all read directly is identified by a few
        // numbers, so a group seen earlier in this batch is found without
        // building and hashing its owned key again.
        let key_lanes = keys
            .iter()
            .map(|key| batch.lanes(*key))
            .collect::<Option<Vec<_>>>();
        let mut memo = Memo::new(controls, keys.len())?;
        let mut composite = Vec::new();
        if keys.len() > 1 {
            composite.reserve_exact(keys.len());
        }
        for lane in 0..batch.len() {
            check_lane_controls(controls, lane)?;
            let position = batch.position(lane)?;
            let single;
            let identity = match key_lanes.as_deref() {
                Some([lanes]) => {
                    single = lanes.identity(position);
                    single.as_slice()
                }
                Some(lanes) => {
                    composite.clear();
                    for column in lanes {
                        let Some(id) = column.identity(position) else {
                            break;
                        };
                        composite.push(id);
                    }
                    composite.as_slice()
                }
                None => &[],
            };
            let remembered = if identity.len() == keys.len() {
                memo.get(identity)
            } else {
                None
            };
            let slot = if let Some(slot) = remembered {
                slot
            } else {
                let slot = self.group_slot(&keys, batch, lane)?;
                if identity.len() == keys.len() {
                    memo.remember(identity, slot)?;
                }
                slot
            };
            let group = self
                .groups
                .record_mut(slot)
                .ok_or_else(|| QueryError::General("typed group position is missing".to_owned()))?;
            for (index, input) in self.inputs.iter().enumerate() {
                if input.grouping
                    || columns[index]
                        .selected
                        .as_ref()
                        .is_some_and(|positions| positions.binary_search(&position).is_err())
                {
                    continue;
                }
                let cell = match &columns[index] {
                    InputColumn {
                        computed: Some(values),
                        ..
                    } => values.cell(0, lane)?,
                    InputColumn {
                        lanes: Some(lanes), ..
                    } => lanes.cell(position)?,
                    InputColumn {
                        column: Some(column),
                        ..
                    } => batch.cell(*column, lane)?,
                    _ => Cell::Integer(1),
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

    /// Distinct lane identities may still describe the same semantic group.
    fn group_slot(
        &mut self,
        keys: &[usize],
        batch: &TypedBatch,
        lane: usize,
    ) -> Result<usize, QueryError> {
        let (key, values) = lane_key(keys, batch, lane)?;
        if let Some(slot) = self.groups.position(&key) {
            return Ok(slot);
        }
        self.memory.add(group_bytes(&key, &values, self.fixed)?)?;
        self.groups.insert(
            key,
            Group {
                values,
                states: templates(self.inputs),
            },
        )?;
        Ok(self.groups.len() - 1)
    }
}

/// Groups found earlier in one batch, by lane identity.
pub(super) struct Memo {
    direct: [Option<usize>; DIRECT_SLOTS],
    direct_count: usize,
    slots: std::collections::HashMap<Box<[u64]>, usize, foldhash::fast::RandomState>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
    entry_bytes: usize,
}

const DIRECT_SLOTS: usize = 16;

fn direct_index(identity: &[u64]) -> Option<usize> {
    let [id] = identity else {
        return None;
    };
    let index = usize::try_from(*id).ok()?;
    (index < DIRECT_SLOTS).then_some(index)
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
            direct: [None; DIRECT_SLOTS],
            direct_count: 0,
            slots: std::collections::HashMap::default(),
            memory: controls.reserve_query_memory(0)?,
            entry_bytes: add(mul(keys, size_of::<u64>())?, 64)?,
        })
    }

    pub(super) fn get(&self, identity: &[u64]) -> Option<usize> {
        if let Some(index) = direct_index(identity) {
            self.direct[index]
        } else {
            self.slots.get(identity).copied()
        }
    }

    pub(super) fn remember(&mut self, identity: &[u64], slot: usize) -> Result<(), QueryError> {
        if self.direct_count + self.slots.len() < Self::LIMIT {
            self.memory.try_grow(self.entry_bytes)?;
            if let Some(index) = direct_index(identity) {
                self.direct_count += usize::from(self.direct[index].is_none());
                self.direct[index] = Some(slot);
            } else {
                self.slots.insert(identity.into(), slot);
            }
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
fn column(join: &mut StarJoin, expr: &Expr) -> Option<String> {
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
    join: &mut StarJoin,
    spec: &AggregateSpec,
    types: &crate::types::Schema,
    plan: &LogicalPlan,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<Option<Input>, QueryError> {
    let function = &spec.function;
    if function.name.eq_ignore_ascii_case("grouping") {
        // GROUPING over the single ROLLUP key: 1 on the grand total, else 0.
        let [argument] = function.args.as_slice() else {
            return Ok(None);
        };
        let names_key = plan
            .group_by
            .iter()
            .any(|key| group_expr_name(key) == group_expr_name(argument));
        return Ok((plan.grouping_subtotal && names_key).then_some(Input {
            column: None,
            expression: None,
            template: State::Count(0),
            filter: None,
            grouping: true,
        }));
    }
    if function.is_distinct() || !function.order_by.is_empty() {
        return Ok(None);
    }
    let Some(template) = State::new(&function.name) else {
        return Ok(None);
    };
    let filter = match function.filter.as_deref() {
        Some(filter) => {
            let Some((filter, _)) = join.canonical(filter) else {
                return Ok(None);
            };
            Some(filter)
        }
        None => None,
    };
    let [argument] = function.args.as_slice() else {
        return Ok(None);
    };
    let mut expression = None;
    let column = if matches!(argument, Expr::Column(name) if name == "*") {
        if !matches!(template, State::Count(_)) {
            return Ok(None);
        }
        None
    } else {
        if !matches!(argument, Expr::Column(_)) {
            if filter.is_some()
                || !matches!(template, State::Sum { .. })
                || !conditional_sum(argument)
            {
                return Ok(None);
            }
            memory.try_grow(crate::sql::parse_analysis::expression_clone_bytes(
                argument,
                0,
                env.controls,
            )?)?;
        }
        let Some((canonical, _)) = join.canonical(argument) else {
            return Ok(None);
        };
        let Some(data_type) = crate::sql::binder::infer_expr_type(
            &canonical,
            types,
            env.user_functions,
            env.parameter_type_oids,
        ) else {
            return Ok(None);
        };
        if !input_supported(&template, &data_type) {
            return Ok(None);
        }
        if let Expr::Column(name) = canonical {
            Some(name)
        } else {
            if !matches!(
                data_type,
                crate::types::DataType::SmallInt
                    | crate::types::DataType::Int
                    | crate::types::DataType::BigInt
            ) {
                return Ok(None);
            }
            expression = Some(SelectItem::Expr {
                expr: canonical,
                alias: None,
            });
            None
        }
    };
    Ok(Some(Input {
        column,
        expression,
        template,
        filter,
        grouping: false,
    }))
}

/// Only deterministic integer CASE branches with plain operands. The ordinary
/// evaluator handles expressions with calls, coercions or external state.
fn conditional_sum(expr: &Expr) -> bool {
    matches!(expr, Expr::Case { operand: None, .. })
        && !expr.any_descendant_or_self(&mut |node| {
            !matches!(
                node,
                Expr::Case { operand: None, .. }
                    | Expr::Column(_)
                    | Expr::IntegerLiteral(_)
                    | Expr::StringLiteral(_)
                    | Expr::BoolLiteral(_)
                    | Expr::Null
                    | Expr::IntegerNegate { .. }
                    | Expr::UnaryNumeric {
                        op: crate::sql::ast::UnaryNumericOp::Minus,
                        ..
                    }
                    | Expr::Binary {
                        op: crate::sql::ast::BinaryOp::Eq
                            | crate::sql::ast::BinaryOp::NotEq
                            | crate::sql::ast::BinaryOp::Gt
                            | crate::sql::ast::BinaryOp::Integer { .. },
                        ..
                    }
            )
        })
}

fn missing_column() -> QueryError {
    QueryError::General("typed star group column is missing from its batch".to_owned())
}

//! Streaming grouped hash aggregate over typed batches from any scan source.
//!
//! Each batch folds into per-group aggregate states and is released before the
//! next one is read, so live memory follows the number of groups, not input
//! rows. Order-sensitive states fold serially. Independent, merge-safe
//! batches may fold in a worker wave and merge in source order.
use super::group_key::{group_bytes, lane_key, same_key, supported_count_input, supported_key};
use super::predicate::{self, Scope};
use super::{float_input, input_supported, Distinct, NumericSum, PreparedSpecs, State};
use crate::app::Cassie;
use crate::executor::batch::{BatchRow, DEFAULT_BATCH_SIZE};
use crate::executor::execution::aggregate_exec::group_memory::GroupMemory;
use crate::executor::execution::aggregate_exec::output_owner;
use crate::executor::operator::{Demand, Operator, Scan};
use crate::executor::scan::Partitioning;
use crate::executor::sort;
use crate::executor::typed_batch::{check_controls, check_lane_controls, Cell, TypedBatch};
use crate::executor::QueryError;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, SelectItem};
use crate::types::semantic::SemanticKey;
use crate::types::semantic_index::{Entry, KeyedMap};
use crate::types::{ColumnName, DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::TypedDecline;
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use std::mem::size_of;

/// Dispatch label recorded when the grouped kernel serves a query.
pub(super) const DISPATCH: &str = "typed-grouped-row-order-fold";

struct Aggregate {
    column: Option<usize>,
    expression: Option<SelectItem>,
    distinct: bool,
    template: State,
    filter: Option<Expr>,
    /// Partials of this aggregate merge exactly (not float SUM or AVG).
    merge_safe: bool,
    /// This state does not retain unbounded heap data from an input lane.
    inline_state: bool,
}

impl Aggregate {
    /// Float SUM and AVG depend on row order, so their partials do not merge.
    fn new(
        column: Option<usize>,
        template: State,
        float_input: bool,
        inline_state: bool,
        filter: Option<Expr>,
    ) -> Self {
        let merge_safe = !(matches!(template, State::Avg { .. })
            || matches!(template, State::Sum { .. }) && float_input)
            && filter.is_none();
        Self {
            column,
            expression: None,
            distinct: false,
            template,
            filter,
            merge_safe,
            inline_state,
        }
    }

    fn supports_ordered_output(&self, schema: &CollectionSchema) -> bool {
        // DISTINCT counts use the same per-group sets regardless of whether
        // the finished groups are ordered. Their filter was checked at binding.
        if self.distinct {
            return true;
        }
        // A direct Boolean column needs only the batch's values and NULL
        // selection semantics.
        (self.inline_state || self.expression.is_some())
            && self.filter.as_ref().is_none_or(|filter| {
                matches!(
                    filter,
                    Expr::Column(name)
                        if resolve(schema, name)
                            .is_some_and(|field| field.data_type == DataType::Boolean)
                )
            })
    }
}

enum Output {
    Key { index: usize, name: ColumnName },
    Aggregate { index: usize, name: ColumnName },
}

pub(super) struct Shape {
    keys: Vec<usize>,
    aggregates: Vec<Aggregate>,
    outputs: Vec<Output>,
    public_output_count: usize,
    /// HAVING over the hidden outputs that follow the public ones.
    having: Option<Expr>,
}

struct Group {
    values: Vec<Value>,
    states: Vec<State>,
    // Only DISTINCT queries allocate per-group sets. Each set owns its keys
    // and reservation through the last input batch.
    distinct: Vec<Option<Distinct>>,
}

struct BatchInput {
    positions: Option<Vec<usize>>,
    projected: Option<TypedBatch>,
}

#[derive(Default)]
struct OutputPreparation {
    aggregates: Vec<Aggregate>,
    outputs: Vec<Output>,
    aggregate_indices: std::collections::HashMap<String, usize>,
}

// The map must retire before the reservation that covers its groups.
pub(super) struct Groups {
    map: KeyedMap<SemanticKey, Group>,
    memory: GroupMemory,
}

impl Groups {
    pub(super) fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Ok(Self {
            map: KeyedMap::new(Some(controls))?,
            memory: GroupMemory::new(controls)?,
        })
    }
}

pub(super) fn execute(
    cassie: &Cassie,
    plan: &LogicalPlan,
    schema: &CollectionSchema,
    scope: Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some((shape, mut prepared)) = prepare(plan, schema, controls)? else {
        controls
            .statement_work()
            .record_typed_decline_reason(TypedDecline::UnsupportedProjection);
        return Ok(None);
    };
    // The new distinct sets belong to column-vector scans. Heap GROUP BY
    // retains its existing row executor for COUNT(DISTINCT ...).
    if shape.aggregates.iter().any(|aggregate| aggregate.distinct)
        && !cassie
            .catalog
            .collection_storage_mode(&schema.collection)
            .is_some_and(
                crate::catalog::collections::CollectionStorageMode::uses_column_store_storage,
            )
    {
        controls
            .statement_work()
            .record_typed_decline_reason(TypedDecline::UnsupportedDistinct);
        return Ok(None);
    }
    if !predicate::prepare(plan.filter.as_ref(), schema, scope.params, &mut prepared)? {
        controls
            .statement_work()
            .record_typed_decline_reason(TypedDecline::UnsupportedPredicate);
        return Ok(None);
    }
    let Some(mut stream) = super::open_filtered(
        cassie,
        scope.session,
        plan,
        scope.params,
        &prepared.fields,
        controls,
    )?
    else {
        controls
            .statement_work()
            .record_typed_decline_reason(TypedDecline::UnavailableTransport);
        return Ok(None);
    };
    let mut groups = Groups::new(controls)?;
    let requested = cassie.runtime.limits().parallel_aggregation_workers.max(1);
    let mut fallback = DISPATCH;
    let mut parallel = None;
    let row_stream = match stream.partitioning(requested)? {
        Some(Partitioning::Parallel(scan)) => {
            parallel = Some(super::vector_waves::consume_grouped(
                &scan,
                &shape,
                &mut groups,
                plan.filter.as_ref(),
                scope,
                controls,
            )?);
            false
        }
        Some(Partitioning::Serial(label)) => {
            if requested > 1 {
                fallback = label;
            }
            false
        }
        None => true,
    };
    let mut input =
        predicate::WhereFilter::new(Scan::new(stream), plan.filter.as_ref(), scope, controls);
    if row_stream && !plan.order.is_empty() {
        let waves = super::workers::consume_grouped(
            cassie,
            &mut input,
            &shape,
            &mut groups,
            scope,
            controls,
        )?;
        fallback = waves.fallback;
        parallel = Some(waves);
    }
    if parallel.is_none() {
        consume_batches(&mut input, |batch| {
            shape.fold(batch, &mut groups, scope, controls)
        })?;
    }
    check_controls(controls)?;
    let rows = finish_groups(&shape, groups, plan, scope, controls)?;
    let rows = finish_outputs(rows, plan, shape.public_output_count, scope, controls)?;
    check_controls(controls)?;
    if let Some(waves) = parallel.filter(|waves| waves.workers > 1) {
        cassie.runtime.record_parallel_aggregation(
            waves.workers,
            waves.partitions,
            waves.rows,
            rows.len(),
        );
    } else {
        cassie
            .runtime
            .record_parallel_aggregation_fallback(fallback);
    }
    tracing::trace!(target: "cassie::typed_profile", event = "typed_grouped_aggregate_complete",
        output_groups = rows.len(),
        current_admitted_query_bytes = controls.current_query_memory_bytes(),
        peak_admitted_query_bytes = controls.peak_query_memory_bytes(),
    );
    Ok(Some(rows))
}

/// Drain the blocking aggregate's input without retaining a joined batch.
pub(super) fn consume_batches(
    input: &mut impl Operator,
    mut fold: impl FnMut(&TypedBatch) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    while let Some(batch) = input.next_batch(Demand::up_to(DEFAULT_BATCH_SIZE))? {
        fold(&batch)?;
        drop(batch);
        #[cfg(test)]
        super::workers::cancel_after_completed_wave();
    }
    Ok(())
}

/// The groups' output rows, keeping only those that pass HAVING.
fn finish_groups(
    shape: &Shape,
    groups: Groups,
    plan: &LogicalPlan,
    scope: Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    let names = shape.output_names();
    let having = shape.having.as_ref().map(|having| {
        let filter = crate::executor::filter::ControlledFilter::new(
            having,
            scope.params,
            scope.search,
            scope.functions,
            scope.session,
            controls,
        );
        super::having::Having::new(filter, having, &names)
    });
    shape.finish(groups, controls, !plan.order.is_empty(), having.as_ref())
}

fn finish_outputs(
    rows: Vec<BatchRow>,
    plan: &LogicalPlan,
    public_output_count: usize,
    scope: Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    // `Shape::finish` kept only the groups that pass HAVING; drop its hidden outputs.
    let rows = if plan.having.is_some() {
        public_rows(rows, public_output_count)
    } else {
        rows
    };
    if plan.order.is_empty() {
        return Ok(rows);
    }
    // The admitted order reads a projected key, which HAVING never hides.
    sort::sort_rows_with_controls(
        rows,
        &sort::EvalInput {
            order: &plan.order,
            projection: &[],
            params: scope.params,
            search_context: None,
            user_functions: scope.functions,
            session: scope.session,
        },
        controls,
    )
}

fn public_rows(rows: Vec<BatchRow>, count: usize) -> Vec<BatchRow> {
    rows.into_iter()
        .map(|row| {
            let query_memory = row.query_memory();
            let operator_memory = row.operator_memory();
            let data_types = row.shared_data_types();
            let (mut entries, mut aliases) = row.into_parts();
            entries.truncate(count);
            aliases.retain(|(_, index)| *index < count);
            BatchRow::with_aliases(entries, aliases)
                .with_query_memory(query_memory)
                .with_operator_memory(operator_memory)
                .with_optional_data_types(data_types)
        })
        .collect()
}

/// The scan fields a grouped plan reads, or why it declines to the row path.
pub(super) fn explain_shape(
    plan: &LogicalPlan,
    schema: &CollectionSchema,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<super::PlanShape, QueryError> {
    let Some((_, mut prepared)) = prepare(plan, schema, controls)? else {
        return Ok(super::PlanShape::Aggregate);
    };
    if !predicate::prepare(plan.filter.as_ref(), schema, params, &mut prepared)? {
        return Ok(super::PlanShape::Expression);
    }
    Ok(super::PlanShape::Fields(std::mem::take(
        &mut prepared.fields,
    )))
}

impl Shape {
    pub(super) fn group_fixed_bytes(&self) -> Result<usize, QueryError> {
        let distinct_bytes = if self.aggregates.iter().any(|aggregate| aggregate.distinct) {
            size_of::<Option<Distinct>>()
        } else {
            0
        };
        Ok(add(
            size_of::<(SemanticKey, Group)>(),
            mul(
                self.aggregates.len(),
                add(size_of::<State>(), distinct_bytes)?,
            )?,
        )?)
    }

    pub(super) fn fold(
        &self,
        batch: &TypedBatch,
        groups: &mut Groups,
        scope: Scope<'_>,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        let mut selection_memory =
            controls.reserve_query_memory(mul(self.aggregates.len(), size_of::<BatchInput>())?)?;
        let mut inputs = Vec::with_capacity(self.aggregates.len());
        for aggregate in &self.aggregates {
            let positions = if let Some(filter) = aggregate.filter.as_ref() {
                let filtered = predicate::filter_batch(batch, filter, scope, controls)?;
                selection_memory.try_grow(mul(filtered.len(), size_of::<usize>())?)?;
                let positions = (0..filtered.len())
                    .map(|lane| filtered.position(lane))
                    .collect::<Result<Vec<_>, _>>()?;
                Some(positions)
            } else {
                None
            };
            let projected = aggregate
                .expression
                .as_ref()
                .map(|item| {
                    batch.project_searching(
                        controls,
                        std::slice::from_ref(item),
                        scope.params,
                        scope.functions,
                        scope.session,
                        scope.search,
                    )
                })
                .transpose()?;
            inputs.push(BatchInput {
                positions,
                projected,
            });
        }
        let fixed = self.group_fixed_bytes()?;
        // A test pause is a boundary that needs its exact deadline check.
        let paused = controls.aggregate_pause_configured();
        let mut lane = 0;
        while lane < batch.len() {
            // Lanes with identical key cells share a group: look it up once.
            let mut end = lane + 1;
            while end < batch.len() && same_key(&self.keys, batch, lane, end)? {
                end += 1;
            }
            check_lane_controls(controls, lane)?;
            let (key, values) = lane_key(&self.keys, batch, lane)?;
            let group = match groups.map.entry(key)? {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    groups
                        .memory
                        .add(group_bytes(entry.key(), &values, fixed)?)?;
                    entry.insert(Group {
                        values,
                        distinct: self.distinct_sets(controls)?,
                        states: self
                            .aggregates
                            .iter()
                            .map(|aggregate| aggregate.template.empty_partial())
                            .collect(),
                    })
                }
            };
            for run in lane..end {
                if run > lane {
                    check_lane_controls(controls, run)?;
                }
                self.update_states(group, batch, run, &inputs, &mut groups.memory, controls)?;
                controls.aggregate_input_retained()?;
                if paused {
                    check_controls(controls)?;
                }
            }
            lane = end;
        }
        Ok(())
    }

    fn distinct_sets(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<Vec<Option<Distinct>>, QueryError> {
        if !self.aggregates.iter().any(|aggregate| aggregate.distinct) {
            return Ok(Vec::new());
        }
        self.aggregates
            .iter()
            .map(|aggregate| {
                aggregate
                    .distinct
                    .then(|| Distinct::new(controls))
                    .transpose()
            })
            .collect()
    }

    /// Folds `lane` into a group's states, honoring each aggregate's FILTER.
    fn update_states(
        &self,
        group: &mut Group,
        batch: &TypedBatch,
        lane: usize,
        inputs: &[BatchInput],
        memory: &mut GroupMemory,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        let position = batch.position(lane)?;
        for (index, (aggregate, state)) in self.aggregates.iter().zip(&mut group.states).enumerate()
        {
            if inputs[index]
                .positions
                .as_ref()
                .is_some_and(|positions| positions.binary_search(&position).is_err())
            {
                continue;
            }
            let cell = if let Some(projected) = &inputs[index].projected {
                projected.cell(0, lane)?
            } else {
                aggregate
                    .column
                    .map_or(Ok(Cell::Integer(1)), |column| batch.cell(column, lane))?
            };
            if let Some(Some(set)) = group.distinct.get_mut(index) {
                if !set.insert(cell, controls)? {
                    continue;
                }
            }
            if aggregate.expression.is_some() {
                let before = sum_bytes(state);
                state.update(cell)?;
                memory.resize(before, sum_bytes(state))?;
            } else {
                state.update(cell)?;
            }
        }
        Ok(())
    }

    /// Whether every aggregate's partial merges exactly, so partitions can
    /// fold independently.
    pub(super) fn merge_safe(&self) -> bool {
        self.aggregates.iter().all(|aggregate| aggregate.merge_safe)
    }

    /// The ordered row-stream worker folds each aggregate's FILTER within
    /// its own batch. Boolean partials still merge exactly after that filter.
    pub(super) fn ordered_row_merge_safe(&self) -> bool {
        self.aggregates.iter().all(|aggregate| {
            aggregate.merge_safe || matches!(aggregate.template, State::Boolean(_))
        })
    }

    /// Merges a later partition's groups into `groups`. A group seen before
    /// keeps its first-seen key values and absorbs the later partial; a new
    /// group joins as is. Output order does not depend on merge order: groups
    /// finish in semantic key order.
    pub(super) fn merge(
        &self,
        groups: &mut Groups,
        later: Groups,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        let Groups { map, memory } = later;
        let fixed = self.group_fixed_bytes()?;
        for (key, group) in map.into_sorted_entries()? {
            check_controls(controls)?;
            match groups.map.entry(key)? {
                Entry::Occupied(entry) => {
                    for (state, partial) in entry.into_mut().states.iter_mut().zip(&group.states) {
                        state.merge_ordered(partial)?;
                    }
                }
                Entry::Vacant(entry) => {
                    groups
                        .memory
                        .add(group_bytes(entry.key(), &group.values, fixed)?)?;
                    entry.insert(group);
                }
            }
        }
        drop(memory);
        Ok(())
    }

    /// Each output row's entry names, in order.
    fn output_names(&self) -> Vec<&str> {
        self.outputs
            .iter()
            .map(|output| {
                let (Output::Key { name, .. } | Output::Aggregate { name, .. }) = output;
                name.as_str()
            })
            .collect()
    }

    /// One output row per group passing `having`, in group key order.
    fn finish(
        &self,
        groups: Groups,
        controls: &QueryExecutionControls,
        ordered_output: bool,
        having: Option<&super::having::Having<'_>>,
    ) -> Result<Vec<BatchRow>, QueryError> {
        let Groups { map, mut memory } = groups;
        let ordered = map.into_sorted_entries()?.into_iter();
        let names = self.outputs.iter().try_fold(0, |bytes, output| {
            let (Output::Key { name, .. } | Output::Aggregate { name, .. }) = output;
            add(bytes, name.len())
        })?;
        let row_bytes = add(
            add(
                size_of::<BatchRow>(),
                mul(self.outputs.len(), size_of::<(ColumnName, Value)>())?,
            )?,
            names,
        )?;
        memory.add(mul(ordered.len(), row_bytes)?)?;
        let mut rows = Vec::with_capacity(ordered.len());
        // One scratch list of finished aggregates serves every group.
        let mut finished = Vec::with_capacity(self.aggregates.len());
        for (position, (_key, group)) in ordered.enumerate() {
            check_lane_controls(controls, position)?;
            let Group { values, states, .. } = group;
            finished.clear();
            for state in states {
                finished.push(state.finish()?);
            }
            let output = |output: &Output| match output {
                Output::Key { index, .. } => &values[*index],
                Output::Aggregate { index, .. } => &finished[*index],
            };
            // A HAVING decided from the outputs alone drops its group before
            // the group's row is built.
            let decided = having
                .and_then(|having| having.decide(|index| self.outputs.get(index).map(output)));
            if decided == Some(false) {
                continue;
            }
            let mut entries = Vec::with_capacity(self.outputs.len());
            for output_spec in &self.outputs {
                let (Output::Key { name, .. } | Output::Aggregate { name, .. }) = output_spec;
                let value = output(output_spec);
                memory.add(value_clone_bytes(value)?)?;
                entries.push((name.clone(), value.clone()));
            }
            let row = BatchRow::from_projected_values(entries);
            if decided.is_none()
                && having
                    .map(|having| having.keeps(&row, position))
                    .transpose()?
                    == Some(false)
            {
                continue;
            }
            if ordered_output {
                memory.add(row.pending_lookup_bytes()?)?;
            }
            rows.push(row);
        }
        output_owner::retain_outputs(rows, memory, Vec::new(), controls)
    }
}

fn sum_bytes(state: &State) -> usize {
    match state {
        State::Sum {
            sum: NumericSum::Exact(value),
            ..
        } => value.heap_bytes(),
        _ => 0,
    }
}

/// Resolves an unqualified column reference to its schema field.
fn resolve<'a>(schema: &'a CollectionSchema, name: &str) -> Option<&'a cassie_catalog::FieldMeta> {
    let reference = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
    if reference.is_qualified() {
        return None;
    }
    schema
        .fields
        .iter()
        .find(|entry| reference.matches_field_name(&entry.name))
}

fn scan_index(prepared: &mut PreparedSpecs, field: &str) -> Result<usize, QueryError> {
    if let Some(index) = prepared.fields.iter().position(|name| name == field) {
        return Ok(index);
    }
    prepared
        .memory
        .try_grow(add(size_of::<String>(), field.len())?)?;
    prepared.fields.push(field.to_owned());
    Ok(prepared.fields.len() - 1)
}

fn case_sum(
    argument: &Expr,
    template: State,
    schema: &CollectionSchema,
    prepared: &mut PreparedSpecs,
    controls: &QueryExecutionControls,
) -> Result<Option<Aggregate>, QueryError> {
    let Some(expr) = super::prepare_expression(
        argument,
        &template,
        schema,
        &mut prepared.fields,
        &mut prepared.memory,
        controls,
    )?
    else {
        return Ok(None);
    };
    let mut aggregate = Aggregate::new(None, template, false, false, None);
    aggregate.expression = Some(SelectItem::Expr { expr, alias: None });
    aggregate.merge_safe = false;
    Ok(Some(aggregate))
}

fn add_aggregate(
    function: &crate::sql::ast::FunctionCall,
    schema: &CollectionSchema,
    prepared: &mut PreparedSpecs,
    aggregates: &mut Vec<Aggregate>,
    controls: &QueryExecutionControls,
) -> Result<Option<usize>, QueryError> {
    if !function.order_by.is_empty()
        || function.is_distinct() && !function.name.eq_ignore_ascii_case("count")
    {
        return Ok(None);
    }
    if let Some(filter) = function.filter.as_deref() {
        prepared
            .memory
            .try_grow(crate::sql::parse_analysis::expression_clone_bytes(
                filter, 0, controls,
            )?)?;
        let supported = if function.is_distinct() {
            predicate::prepare(Some(filter), schema, &[], prepared)?
        } else {
            predicate::collect_fields(filter, schema, &mut prepared.fields, &mut prepared.memory)?
        };
        if !supported {
            return Ok(None);
        }
    }
    let Some(template) = State::new(&function.name) else {
        return Ok(None);
    };
    let [argument] = function.args.as_slice() else {
        return Ok(None);
    };
    if matches!(argument, Expr::Case { .. })
        && matches!(template, State::Sum { .. })
        && function.filter.is_none()
    {
        let Some(aggregate) = case_sum(argument, template, schema, prepared, controls)? else {
            return Ok(None);
        };
        let index = aggregates.len();
        aggregates.push(aggregate);
        return Ok(Some(index));
    }
    let Expr::Column(argument) = argument else {
        return Ok(None);
    };
    if function.is_distinct()
        && !resolve(schema, argument).is_some_and(|field| supported_key(&field.data_type))
    {
        return Ok(None);
    }
    let mut requires_order = false;
    let mut inline_state = true;
    let column = match template {
        State::Boolean(_) => {
            let Some(field) = resolve(schema, argument) else {
                return Ok(None);
            };
            if !input_supported(&template, &field.data_type) {
                return Ok(None);
            }
            Some(scan_index(prepared, argument)?)
        }
        State::Count(_) if argument == "*" => None,
        _ => {
            let Some(field) = resolve(schema, argument) else {
                return Ok(None);
            };
            let supported = matches!(template, State::Count(_))
                && supported_count_input(&field.data_type)
                || input_supported(&template, &field.data_type);
            if !supported {
                return Ok(None);
            }
            requires_order = float_input(&field.data_type);
            inline_state = match &template {
                State::MinMax { .. } => false,
                State::Sum { .. } | State::Avg { .. } => !matches!(
                    field.data_type,
                    DataType::Extended(crate::types::extended::ExtendedType::Numeric(_))
                ),
                State::Count(_) | State::Boolean(_) => true,
            };
            Some(scan_index(prepared, argument)?)
        }
    };
    let index = aggregates.len();
    let mut aggregate = Aggregate::new(
        column,
        template,
        requires_order,
        inline_state,
        function.filter.as_deref().cloned(),
    );
    if function.is_distinct() {
        aggregate.distinct = true;
        aggregate.merge_safe = false;
    }
    aggregates.push(aggregate);
    Ok(Some(index))
}

/// Accepts GROUP BY bare native/text columns with COUNT, SUM, MIN, MAX and AVG.
///
/// Other expressions, qualified names, unsupported keys and aggregate modifiers
/// decline to the row path.
fn prepare(
    plan: &LogicalPlan,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<Option<(Shape, PreparedSpecs)>, QueryError> {
    let memory = controls.reserve_query_memory(mul(
        add(plan.projection.len(), plan.group_by.len())?,
        add(size_of::<Aggregate>(), size_of::<Output>())?,
    )?)?;
    let mut prepared = PreparedSpecs {
        specs: Vec::new(),
        fields: Vec::new(),
        memory,
    };
    let mut keys = Vec::with_capacity(plan.group_by.len());
    let mut key_fields = Vec::with_capacity(plan.group_by.len());
    for expr in &plan.group_by {
        let Expr::Column(name) = expr else {
            return Ok(None);
        };
        let Some(field) = resolve(schema, name) else {
            return Ok(None);
        };
        if !supported_key(&field.data_type) {
            return Ok(None);
        }
        keys.push(scan_index(&mut prepared, name)?);
        key_fields.push(field.name.as_str());
    }
    let mut output = OutputPreparation::default();
    if !prepare_outputs(
        plan,
        schema,
        controls,
        &key_fields,
        &mut prepared,
        &mut output,
    )? {
        return Ok(None);
    }
    if !plan.order.is_empty()
        && !output
            .aggregates
            .iter()
            .all(|aggregate| aggregate.supports_ordered_output(schema))
    {
        return Ok(None);
    }
    let public_output_count = output.outputs.len();
    let having = match plan.having.as_ref() {
        Some(having) => {
            let Some(having) = super::having::bind_outputs(having, &mut |leaf| {
                bind_having_output(
                    leaf,
                    schema,
                    controls,
                    &key_fields,
                    &mut prepared,
                    &mut output,
                )
            })?
            else {
                return Ok(None);
            };
            Some(having)
        }
        None => None,
    };
    Ok(Some((
        Shape {
            keys,
            aggregates: output.aggregates,
            outputs: output.outputs,
            public_output_count,
            having,
        },
        prepared,
    )))
}

fn prepare_outputs(
    plan: &LogicalPlan,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
    key_fields: &[&str],
    prepared: &mut PreparedSpecs,
    output: &mut OutputPreparation,
) -> Result<bool, QueryError> {
    for item in &plan.projection {
        match item {
            SelectItem::Column { name, alias } => {
                let Some(field) = resolve(schema, name) else {
                    return Ok(false);
                };
                let Some(index) = key_fields.iter().position(|key| *key == field.name) else {
                    return Ok(false);
                };
                let name = alias.clone().unwrap_or_else(|| {
                    crate::sql::ColumnIdentifierPath::parse(name)
                        .map_or_else(|_| name.clone(), |column| column.implicit_output_label())
                });
                prepared.memory.try_grow(name.len())?;
                output.outputs.push(Output::Key {
                    index,
                    name: name.into(),
                });
            }
            SelectItem::Function { function, alias } => {
                let signature = crate::executor::execution::aggregate_signature(function);
                let Some(index) =
                    aggregate_index(function, &signature, schema, controls, prepared, output)?
                else {
                    return Ok(false);
                };
                let name = alias.clone().unwrap_or_else(|| function.name.clone());
                prepared.memory.try_grow(name.len())?;
                output.outputs.push(Output::Aggregate {
                    index,
                    name: name.into(),
                });
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Adds the hidden output HAVING reads for `leaf`, a group key or an
/// aggregate call. Its name is HAVING's own, so no select list alias shadows it.
/// A key's name ends with its column, whose settings a search of it uses.
fn bind_having_output(
    leaf: &Expr,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
    key_fields: &[&str],
    prepared: &mut PreparedSpecs,
    output: &mut OutputPreparation,
) -> Result<Option<String>, QueryError> {
    let mut name = format!("__cassie_having_{}", output.outputs.len());
    let hidden = match leaf {
        Expr::Column(column) => {
            name = format!("{name}.{column}");
            resolve(schema, column)
                .and_then(|field| key_fields.iter().position(|key| *key == field.name))
                .map(|index| Output::Key {
                    index,
                    name: name.as_str().into(),
                })
        }
        Expr::Function(function) => {
            let signature = crate::executor::execution::aggregate_signature(function);
            aggregate_index(function, &signature, schema, controls, prepared, output)?.map(
                |index| Output::Aggregate {
                    index,
                    name: name.as_str().into(),
                },
            )
        }
        _ => None,
    };
    let Some(hidden) = hidden else {
        return Ok(None);
    };
    prepared.memory.try_grow(name.len())?;
    output.outputs.push(hidden);
    Ok(Some(name))
}

fn aggregate_index(
    function: &crate::sql::ast::FunctionCall,
    signature: &str,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
    prepared: &mut PreparedSpecs,
    output: &mut OutputPreparation,
) -> Result<Option<usize>, QueryError> {
    if let Some(index) = output.aggregate_indices.get(signature) {
        return Ok(Some(*index));
    }
    let Some(index) = add_aggregate(function, schema, prepared, &mut output.aggregates, controls)?
    else {
        return Ok(None);
    };
    output.aggregate_indices.insert(signature.to_owned(), index);
    Ok(Some(index))
}

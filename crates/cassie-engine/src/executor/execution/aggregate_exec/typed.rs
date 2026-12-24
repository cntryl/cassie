//! Streaming numeric aggregate boundary over the common typed transport.
use super::super::index_read::named_rows::{rows_to_read, Reader};
use super::boolean;
use super::state::{AvgSum, NumericSum};
use super::QueryError;
use crate::app::{Cassie, CassieSession};
use crate::catalog::FunctionMeta;
use crate::executor::batch::{BatchRow, DEFAULT_BATCH_SIZE};
use crate::executor::execution::plan_inspection::SearchFields;
use crate::executor::execution::source::{stored_table_context, SourceExecutionEnv};
use crate::executor::filter::SearchContext;
use crate::executor::scan;
use crate::executor::typed_batch::{
    check_controls, check_lane_controls, Cell, ChunkVisit, TypedBatch,
};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, QuerySource, SelectItem};
use crate::types::semantic::SemanticKey;
use crate::types::semantic_index::KeyedSet;
use crate::types::typed::TypedValue;
use crate::types::{ColumnName, DataType, Value};
use cassie_executor::aggregate::boolean::BooleanState;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use cassie_storage::adapter::RowTraversal;
use std::mem::size_of;
use std::sync::Arc;

mod group_key;
mod grouped;
mod having;
mod partials;
mod predicate;
mod star;
mod star_groups;
mod vector_waves;
mod workers;

pub(in crate::executor::execution) use star::try_execute as try_execute_star;
pub(in crate::executor::execution) use star_groups::try_execute as try_execute_star_groups;

pub(super) enum State {
    Boolean(BooleanState),
    Count(i64),
    Sum { sum: NumericSum, seen: bool },
    Avg { sum: AvgSum, count: usize },
    MinMax { selected: Option<Value>, max: bool },
}

impl State {
    fn new(name: &str) -> Option<Self> {
        if let Some(state) = boolean::state_for(name) {
            return Some(Self::Boolean(state));
        }
        if name.eq_ignore_ascii_case("count") {
            Some(Self::Count(0))
        } else if name.eq_ignore_ascii_case("sum") {
            Some(Self::Sum {
                sum: NumericSum::default(),
                seen: false,
            })
        } else if name.eq_ignore_ascii_case("avg") {
            Some(Self::Avg {
                sum: AvgSum::default(),
                count: 0,
            })
        } else if name.eq_ignore_ascii_case("min") || name.eq_ignore_ascii_case("max") {
            Some(Self::MinMax {
                selected: None,
                max: name.eq_ignore_ascii_case("max"),
            })
        } else {
            None
        }
    }

    fn update(&mut self, cell: Cell<'_>) -> Result<(), QueryError> {
        let cell = match cell {
            Cell::Scalar(Value::Int64(value)) => Cell::Integer(*value),
            Cell::Scalar(Value::Float64(value)) => Cell::Float(*value),
            Cell::Scalar(Value::Bool(value)) => Cell::Boolean(*value),
            Cell::Scalar(Value::Null) => Cell::Null,
            cell => cell,
        };
        if matches!(cell, Cell::Null) {
            return Ok(());
        }
        match self {
            Self::Boolean(state) => match cell {
                Cell::Boolean(value) => state.update(value),
                _ => return Err(invalid_input()),
            },
            Self::Count(count) => {
                *count = count.checked_add(1).ok_or_else(count_overflow)?;
            }
            Self::Sum { sum, seen } => {
                match cell {
                    Cell::Integer(value) => sum.add_int(value),
                    Cell::Float(value) => sum.add_float(value),
                    Cell::Scalar(Value::Typed(TypedValue::Numeric(value))) => {
                        sum.add_numeric(value)?;
                    }
                    Cell::Scalar(Value::Typed(TypedValue::Real(value))) => sum.add_real(*value),
                    _ => return Err(invalid_input()),
                }
                *seen = true;
            }
            Self::Avg { sum, count } => {
                match cell {
                    Cell::Integer(value) => sum.add_int(value),
                    Cell::Float(value) => sum.add_float(value),
                    Cell::Scalar(Value::Typed(TypedValue::Numeric(value))) => {
                        sum.add_numeric(value)?;
                    }
                    Cell::Scalar(Value::Typed(TypedValue::Real(value))) => {
                        sum.add_float(f64::from(*value));
                    }
                    _ => return Err(invalid_input()),
                }
                *count = count.checked_add(1).ok_or_else(count_overflow)?;
            }
            Self::MinMax { selected, max } => {
                let value = cell.to_owned();
                if selected.as_ref().is_none_or(|previous| {
                    let order = crate::executor::semantic::compare_values(&value, previous);
                    if *max {
                        order.is_gt()
                    } else {
                        order.is_lt()
                    }
                }) {
                    *selected = Some(value);
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<Value, QueryError> {
        match self {
            Self::Boolean(state) => Ok(state.finish()),
            Self::Count(count) => Ok(Value::Int64(count)),
            Self::Sum { sum, seen: true } => sum.finish_value().map_err(QueryError::from),
            Self::Sum { seen: false, .. } | Self::Avg { count: 0, .. } => Ok(Value::Null),
            Self::Avg { sum, count } => sum.finish_mean(count).map_err(QueryError::from),
            Self::MinMax { selected, .. } => Ok(selected.unwrap_or(Value::Null)),
        }
    }
}

struct Spec {
    column: Option<usize>,
    name: String,
    state: State,
    merge_safe: bool,
    distinct: Option<Distinct>,
    filter: Option<Expr>,
    expression: Option<Expr>,
}

struct Distinct {
    keys: KeyedSet<SemanticKey>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
}

impl Distinct {
    fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Ok(Self {
            keys: KeyedSet::new(Some(controls))?,
            memory: controls.reserve_query_memory(0)?,
        })
    }

    fn insert(
        &mut self,
        cell: Cell<'_>,
        controls: &QueryExecutionControls,
    ) -> Result<bool, QueryError> {
        if matches!(cell, Cell::Null) {
            return Ok(false);
        }
        let value = cell.to_owned();
        let key = SemanticKey::single(&value);
        if self.keys.contains(&key) {
            return Ok(false);
        }
        self.memory.try_grow(add(
            key.estimated_bytes(),
            add(size_of::<SemanticKey>(), 64)?,
        )?)?;
        self.keys.insert(key)?;
        controls.check_interruption()?;
        Ok(true)
    }
}

fn count_overflow() -> QueryError {
    QueryError::General("aggregate integer overflow".to_owned())
}

fn invalid_input() -> QueryError {
    QueryError::General("invalid typed aggregate numeric input".to_owned())
}

fn consume(
    state: &mut State,
    column: Option<usize>,
    batch: &TypedBatch,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    for lane in 0..batch.len() {
        check_lane_controls(controls, lane)?;
        let cell = column.map_or(Ok(Cell::Integer(1)), |column| batch.cell(column, lane))?;
        state.update(cell)?;
        controls.aggregate_input_retained()?;
        check_lane_controls(controls, lane.saturating_add(1))?;
    }
    Ok(())
}

fn consume_spec(
    spec: &mut Spec,
    batch: &TypedBatch,
    scope: predicate::Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let params = scope.params;
    let filtered;
    let input = if let Some(filter) = spec.filter.as_ref() {
        filtered = predicate::filter_batch(batch, filter, scope, controls)?;
        &filtered
    } else {
        batch
    };
    if let Some(expression) = spec.expression.as_ref() {
        if spec.distinct.is_none()
            && !controls.pauses_aggregate_input()
            && consume_expression_chunks(&mut spec.state, input, expression, params, controls)?
        {
            return check_controls(controls);
        }
        let (state, distinct) = (&mut spec.state, &mut spec.distinct);
        let native = input.visit_native(controls, expression, params, |lane, cell| {
            check_lane_controls(controls, lane)?;
            if let Some(distinct) = distinct.as_mut() {
                if !distinct.insert(cell, controls)? {
                    return Ok(());
                }
            }
            state.update(cell)?;
            controls.aggregate_input_retained()?;
            check_lane_controls(controls, lane.saturating_add(1))
        })?;
        if native {
            return check_controls(controls);
        }
    }
    if spec.distinct.is_none()
        && spec.expression.is_none()
        && !controls.pauses_aggregate_input()
        && consume_integer_lanes(spec, input, controls)?
    {
        return check_controls(controls);
    }
    let projected;
    let (batch, column) = if let Some(expression) = spec.expression.as_ref() {
        projected = input.project_searching(
            controls,
            &[SelectItem::Expr {
                expr: expression.clone(),
                alias: None,
            }],
            params,
            scope.functions,
            scope.session,
            scope.search,
        )?;
        (&projected, Some(0))
    } else {
        (input, spec.column)
    };
    for lane in 0..batch.len() {
        check_lane_controls(controls, lane)?;
        let cell = column.map_or(Ok(Cell::Integer(1)), |column| batch.cell(column, lane))?;
        if let Some(distinct) = spec.distinct.as_mut() {
            if !distinct.insert(cell, controls)? {
                continue;
            }
        }
        spec.state.update(cell)?;
        controls.aggregate_input_retained()?;
        check_lane_controls(controls, lane.saturating_add(1))?;
    }
    check_controls(controls)?;
    Ok(())
}

/// Folds a COUNT, SUM or AVG of an expression, a chunk of lanes at a time
/// where its shape allows. `false` leaves the state untouched for the
/// non-native paths.
fn consume_expression_chunks(
    state: &mut State,
    batch: &TypedBatch,
    expression: &Expr,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    if matches!(state, State::Boolean(_) | State::MinMax { .. }) {
        return Ok(false);
    }
    batch.visit_integer_chunks(controls, expression, params, |visit| match visit {
        ChunkVisit::Chunk { values, valid } => match &mut *state {
            State::Count(count) => {
                let valid = i64::try_from(valid.iter().filter(|valid| **valid).count())
                    .map_err(|_| count_overflow())?;
                *count = count.checked_add(valid).ok_or_else(count_overflow)?;
                Ok(())
            }
            State::Sum { sum, seen } => {
                for (value, valid) in values.iter().zip(valid) {
                    if *valid {
                        sum.add_int(*value);
                        *seen = true;
                    }
                }
                Ok(())
            }
            State::Avg { sum, count } => {
                let mut valid_count = 0_usize;
                for (value, valid) in values.iter().zip(valid) {
                    if *valid {
                        sum.add_int(*value);
                        valid_count += 1;
                    }
                }
                *count = count.checked_add(valid_count).ok_or_else(count_overflow)?;
                Ok(())
            }
            State::Boolean(_) | State::MinMax { .. } => Err(QueryError::General(
                "chunked aggregate state is not an integer fold".to_owned(),
            )),
        },
        ChunkVisit::Lane(lane, cell) => {
            check_lane_controls(controls, lane)?;
            state.update(cell)?;
            check_lane_controls(controls, lane.saturating_add(1))
        }
    })
}

/// Folds a COUNT, SUM or AVG of stored integers without per-lane cell
/// dispatch, exactly as the per-lane loop folds them. `false` leaves the spec
/// untouched for that loop.
fn consume_integer_lanes(
    spec: &mut Spec,
    batch: &TypedBatch,
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    let Some(column) = spec.column else {
        // `COUNT(*)` counts every lane and reads no value, so it checks
        // interruption once, as a loop's first lane does.
        let State::Count(count) = &mut spec.state else {
            return Ok(false);
        };
        check_lane_controls(controls, 0)?;
        let lanes = i64::try_from(batch.len()).map_err(|_| count_overflow())?;
        *count = count.checked_add(lanes).ok_or_else(count_overflow)?;
        return Ok(true);
    };
    let Some(lanes) = batch.integer_lanes(column) else {
        return Ok(false);
    };
    match &mut spec.state {
        State::Count(count) => lanes.try_for_each_valid(
            |lane| check_lane_controls(controls, lane),
            |_| {
                *count = count.checked_add(1).ok_or_else(count_overflow)?;
                Ok(())
            },
        )?,
        State::Sum { sum, seen } => lanes.try_for_each_valid(
            |lane| check_lane_controls(controls, lane),
            |value| {
                sum.add_int(value);
                *seen = true;
                Ok(())
            },
        )?,
        State::Avg { sum, count } => lanes.try_for_each_valid(
            |lane| check_lane_controls(controls, lane),
            |value| {
                sum.add_int(value);
                *count = count.checked_add(1).ok_or_else(count_overflow)?;
                Ok(())
            },
        )?,
        State::Boolean(_) | State::MinMax { .. } => return Ok(false),
    }
    Ok(true)
}

/// What a typed aggregate reads, as EXPLAIN reports it.
pub(in crate::executor::execution) enum PlanShape {
    /// The aggregate runs typed over these scan fields.
    Fields(Vec<String>),
    /// The aggregate shape declines to the row path.
    Aggregate,
    /// The filter holds an expression the typed path cannot evaluate.
    Expression,
}

/// The decision [`try_execute`] makes before it opens a scan, without opening one.
pub(in crate::executor::execution) fn explain_shape(
    plan: &LogicalPlan,
    schema: &cassie_catalog::CollectionSchema,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<PlanShape, QueryError> {
    if !eligible(plan) {
        return Ok(PlanShape::Aggregate);
    }
    if !plan.group_by.is_empty() {
        return grouped::explain_shape(plan, schema, params, controls);
    }
    let Some(mut prepared) = prepare_specs(plan, schema, controls)? else {
        return Ok(PlanShape::Aggregate);
    };
    if !predicate::prepare(plan.filter.as_ref(), schema, params, &mut prepared)? {
        return Ok(PlanShape::Expression);
    }
    Ok(PlanShape::Fields(std::mem::take(&mut prepared.fields)))
}

/// Folds an aggregate over one stored table from typed batches, or declines.
pub(in crate::executor::execution) fn try_execute_table(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let SourceExecutionEnv {
        cassie,
        session,
        params,
        user_functions: functions,
        controls,
        ..
    } = *env;
    if !eligible(plan) || calls_routine_subquery(plan, functions) {
        return Ok(None);
    }
    check_controls(controls)?;
    let floor = mul(DEFAULT_BATCH_SIZE, size_of::<Value>())?;
    if controls
        .query_memory_budget_bytes
        .saturating_sub(controls.current_query_memory_bytes())
        < floor
    {
        return Ok(None);
    }
    let QuerySource::Collection(collection) = &plan.source else {
        return Ok(None);
    };
    if crate::catalog::virtual_views::schema(collection).is_some()
        || cassie.catalog.get_view(collection).is_some()
        || !scan::uses_controlled_row_scan(cassie, collection)
    {
        return Ok(None);
    }
    let (schema, _schema_memory) = cassie
        .catalog
        .clone_schema_with_controls(collection, controls)?;
    let Some(schema) = schema else {
        return Ok(None);
    };
    let search = table_search(env, plan, collection, &schema)?;
    let scope = predicate::Scope {
        params,
        session,
        functions,
        search: search.as_ref(),
    };
    if !plan.group_by.is_empty() {
        return grouped::execute(cassie, plan, &schema, scope, controls);
    }
    let Some(mut prepared) = prepare_specs(plan, &schema, controls)? else {
        return Ok(None);
    };
    if !predicate::prepare(plan.filter.as_ref(), &schema, params, &mut prepared)? {
        return Ok(None);
    }
    let Some(mut stream) =
        open_filtered(cassie, session, plan, params, &prepared.fields, controls)?
    else {
        return Ok(None);
    };
    crate::executor::execution::projected_read::prune_stream(
        &mut stream,
        plan.filter.as_ref(),
        &|field| crate::executor::scan::field_data_type(Some(&schema), field).cloned(),
    );
    configure_cached_filter(cassie, plan, &prepared.specs, &mut stream);
    let diagnostic = workers::consume_stream(
        cassie,
        stream,
        &mut prepared.specs,
        plan.filter.as_ref(),
        scope,
        controls,
    )?;
    check_controls(controls)?;
    if controls.max_result_rows == 0 {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "query result row limit exceeded".to_owned(),
        )
        .into());
    }
    let output = vec![finish_row(prepared.specs, controls)?];
    check_controls(controls)?;
    record_workers(cassie, &diagnostic);
    // Operator completion is separate from the enclosing SQL result publication.
    tracing::trace!(target: "cassie::typed_profile", event = "typed_aggregate_complete",
        selected_input_rows = diagnostic.rows, workers = diagnostic.workers,
        aggregate_fields = output.first().map_or(0, |row| row.entries().len()),
        current_admitted_query_bytes = controls.current_query_memory_bytes(),
        peak_admitted_query_bytes = controls.peak_query_memory_bytes(),
    );
    Ok(Some(output))
}

fn record_workers(cassie: &Cassie, diagnostic: &workers::Diagnostics) {
    if diagnostic.workers > 1 {
        cassie.runtime.record_parallel_aggregation(
            diagnostic.workers,
            diagnostic.partitions,
            diagnostic.rows,
            1,
        );
    } else {
        cassie
            .runtime
            .record_parallel_aggregation_fallback(diagnostic.fallback);
    }
}

/// The settings of the columns of `collection` that the plan searches. Reads no
/// statistics for a plan that this path declines.
fn table_search(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    collection: &str,
    schema: &cassie_catalog::CollectionSchema,
) -> Result<Option<SearchContext>, QueryError> {
    let searched = SearchFields::for_plan(plan, env.params);
    if searched.references.is_empty()
        || !matches!(
            explain_shape(plan, schema, env.params, env.controls)?,
            PlanShape::Fields(_)
        )
    {
        return Ok(None);
    }
    let references = searched.references.iter().collect::<Vec<_>>();
    stored_table_context(env, collection, &references, searched.needs_statistics()).map(Some)
}

/// A routine that reads a subquery needs the row path's resolver.
fn calls_routine_subquery(
    plan: &LogicalPlan,
    functions: &std::collections::HashMap<String, FunctionMeta>,
) -> bool {
    input_calls_routine_subquery(plan, functions)
        || plan.having.iter().any(|having| {
            crate::executor::filter::expression_contains_routine_subquery(having, functions)
        })
}

/// [`calls_routine_subquery`] for WHERE and the select list alone. A grouped
/// join runs HAVING and ORDER BY on its group rows, with a resolver.
fn input_calls_routine_subquery(
    plan: &LogicalPlan,
    functions: &std::collections::HashMap<String, FunctionMeta>,
) -> bool {
    plan.filter.iter().any(|filter| {
        crate::executor::filter::expression_contains_routine_subquery(filter, functions)
    }) || crate::executor::execution::exists_projection::contains_routine_subquery(
        &plan.projection,
        functions,
    )
}

/// The one result row of an aggregate without groups.
fn finish_row(specs: Vec<Spec>, controls: &QueryExecutionControls) -> Result<BatchRow, QueryError> {
    let bytes = specs.iter().try_fold(
        add(
            add(
                size_of::<BatchRow>(),
                mul(specs.len(), size_of::<(ColumnName, Value)>())?,
            )?,
            add(
                size_of::<cassie_runtime::controls::QueryMemoryReservation>(),
                2 * size_of::<usize>(),
            )?,
        )?,
        |bytes, spec| add(bytes, spec.name.capacity()),
    )?;
    let output_memory = Arc::new(controls.reserve_query_memory(bytes)?);
    let mut values = Vec::with_capacity(specs.len());
    for spec in specs {
        values.push((spec.name.into(), spec.state.finish()?));
    }
    Ok(BatchRow::from_projected_values(values).with_query_memory(Some(output_memory)))
}

/// The rows of the plan's table that its filter can accept, by columns.
fn open_filtered<'a>(
    cassie: &'a Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    fields: &[String],
    controls: &'a QueryExecutionControls,
) -> Result<Option<scan::TypedScanStream<'a>>, QueryError> {
    let Some(collection) = crate::sql::physical_collection(&plan.source) else {
        return Ok(None);
    };
    let rows = rows_to_read(
        cassie,
        session,
        plan,
        params,
        (Reader::Columns, RowTraversal::CompleteSource),
        controls,
    )?;
    scan::TypedScanStream::open_with_traversal(
        cassie,
        session,
        collection,
        fields,
        rows.traversal(),
        controls,
    )
}

fn configure_cached_filter(
    cassie: &Cassie,
    plan: &LogicalPlan,
    specs: &[Spec],
    stream: &mut scan::TypedScanStream<'_>,
) {
    let Some(predicate) = plan.filter.as_ref() else {
        return;
    };
    if cassie.runtime.limits().parallel_aggregation_workers <= 1
        && specs.iter().all(|spec| {
            matches!(spec.state, State::Count(_) | State::Sum { .. })
                && spec.filter.is_none()
                && spec.distinct.is_none()
                && spec.expression.is_none()
        })
    {
        stream.pack_cached_integer_where(predicate, |reference, stored| reference == stored);
    }
}

struct PreparedSpecs {
    specs: Vec<Spec>,
    fields: Vec<String>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
}

fn prepare_specs(
    plan: &LogicalPlan,
    schema: &cassie_catalog::CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<Option<PreparedSpecs>, QueryError> {
    let mut memory = controls.reserve_query_memory(mul(
        plan.projection.len(),
        add(size_of::<Spec>(), size_of::<String>())?,
    )?)?;
    let mut specs = Vec::with_capacity(plan.projection.len());
    let mut fields = Vec::with_capacity(plan.projection.len());
    for item in &plan.projection {
        let SelectItem::Function { function, alias } = item else {
            return Ok(None);
        };
        let Some(spec) = prepare_spec(
            function,
            alias.as_deref(),
            schema,
            controls,
            &mut fields,
            &mut memory,
        )?
        else {
            return Ok(None);
        };
        specs.push(spec);
    }
    Ok(Some(PreparedSpecs {
        specs,
        fields,
        memory,
    }))
}

fn prepare_spec(
    function: &crate::sql::ast::FunctionCall,
    alias: Option<&str>,
    schema: &cassie_catalog::CollectionSchema,
    controls: &QueryExecutionControls,
    fields: &mut Vec<String>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<Option<Spec>, QueryError> {
    if !function.order_by.is_empty()
        || function.is_distinct() && !function.name.eq_ignore_ascii_case("count")
    {
        return Ok(None);
    }
    let Some(state) = State::new(&function.name) else {
        return Ok(None);
    };
    if let Some(filter) = function.filter.as_deref() {
        memory.try_grow(crate::sql::parse_analysis::expression_clone_bytes(
            filter, 0, controls,
        )?)?;
        if !predicate::collect_fields(filter, schema, fields, memory)? {
            return Ok(None);
        }
    }
    let [argument] = function.args.as_slice() else {
        return Ok(None);
    };
    let direct_field = match argument {
        Expr::Column(field) => Some(field.as_str()),
        _ => None,
    };
    memory.try_grow(mul(
        add(
            direct_field.map_or(128, str::len),
            add(function.name.len(), alias.map_or(0, str::len))?,
        )?,
        64,
    )?)?;
    let (column, merge_safe, expression) =
        if direct_field == Some("*") && matches!(state, State::Count(_)) {
            if function.is_distinct() {
                return Ok(None);
            }
            (None, true, None)
        } else if let Some(field) = direct_field {
            let Some((column, merge_safe)) =
                prepare_direct_field(field, &state, schema, fields, memory)?
            else {
                return Ok(None);
            };
            (Some(column), merge_safe, None)
        } else {
            let Some(expression) =
                prepare_expression(argument, &state, schema, fields, memory, controls)?
            else {
                return Ok(None);
            };
            (None, false, Some(expression))
        };
    Ok(Some(Spec {
        column,
        name: alias.unwrap_or(function.name.as_str()).to_owned(),
        state,
        merge_safe: merge_safe && !function.is_distinct() && function.filter.is_none(),
        distinct: function
            .is_distinct()
            .then(|| Distinct::new(controls))
            .transpose()?,
        filter: function.filter.as_deref().cloned(),
        expression,
    }))
}

fn prepare_direct_field(
    field: &str,
    state: &State,
    schema: &cassie_catalog::CollectionSchema,
    fields: &mut Vec<String>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<Option<(usize, bool)>, QueryError> {
    let Ok(reference) = crate::sql::ColumnIdentifierPath::parse(field) else {
        return Ok(None);
    };
    if reference.is_qualified() {
        return Ok(None);
    }
    let Some(entry) = schema
        .fields
        .iter()
        .find(|entry| reference.matches_field_name(&entry.name))
    else {
        return Ok(None);
    };
    if !input_supported(state, &entry.data_type) {
        return Ok(None);
    }
    let index = fields
        .iter()
        .position(|name| name == field)
        .unwrap_or(fields.len());
    if index == fields.len() {
        memory.try_grow(field.len())?;
        fields.push(field.to_owned());
    }
    let merge_safe = !(matches!(state, State::Avg { .. })
        || matches!(state, State::Sum { .. }) && float_input(&entry.data_type));
    Ok(Some((index, merge_safe)))
}

fn prepare_expression(
    expression: &Expr,
    state: &State,
    schema: &cassie_catalog::CollectionSchema,
    fields: &mut Vec<String>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
    controls: &QueryExecutionControls,
) -> Result<Option<Expr>, QueryError> {
    memory.try_grow(crate::sql::parse_analysis::expression_clone_bytes(
        expression, 0, controls,
    )?)?;
    if !predicate::collect_fields(expression, schema, fields, memory)? {
        return Ok(None);
    }
    let source_schema = crate::types::Schema::from_iter(
        schema
            .fields
            .iter()
            .map(|field| (field.name.clone(), field.data_type.clone())),
    );
    let Some(data_type) = crate::sql::binder::infer_expr_type(
        expression,
        &source_schema,
        &std::collections::HashMap::new(),
        &[],
    ) else {
        return Ok(None);
    };
    Ok(input_supported(state, &data_type).then(|| expression.clone()))
}

pub(super) fn input_supported(state: &State, data_type: &DataType) -> bool {
    match state {
        State::Boolean(_) => data_type == &DataType::Boolean,
        State::Count(_) => !matches!(
            data_type,
            DataType::Json
                | DataType::Jsonb
                | DataType::JsonPath
                | DataType::Array(_)
                | DataType::Composite(_)
                | DataType::Domain(_)
                | DataType::Enum(_)
                | DataType::Vector(_)
        ),
        State::Sum { .. } | State::Avg { .. } => matches!(
            data_type,
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Extended(
                    crate::types::extended::ExtendedType::Real
                        | crate::types::extended::ExtendedType::Numeric(_)
                )
        ),
        State::MinMax { .. } => !matches!(
            data_type,
            DataType::Json
                | DataType::Jsonb
                | DataType::JsonPath
                | DataType::Array(_)
                | DataType::Composite(_)
                | DataType::Domain(_)
                | DataType::Enum(_)
                | DataType::Vector(_)
        ),
    }
}

pub(super) fn float_input(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Float | DataType::Extended(crate::types::extended::ExtendedType::Real)
    )
}

fn eligible(plan: &LogicalPlan) -> bool {
    !plan.projection.is_empty()
        && plan.command.is_none()
        && plan.ctes.is_empty()
        && !plan.grouping_subtotal
        && (plan.having.is_none() || !plan.group_by.is_empty())
        // The batch HAVING filter has no subquery resolver.
        && plan.having.as_ref().is_none_or(|having| {
            !having.any_descendant_or_self(&mut |node| {
                matches!(node, Expr::Exists(_) | Expr::Subquery(_))
            })
        })
        && (plan.order.is_empty() || projected_group_order(plan))
        && plan.limit.is_none()
        && plan.offset.is_none()
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.set.is_none()
}

/// Recognizes an ORDER BY that can read the finished key column directly.
fn projected_group_order(plan: &LogicalPlan) -> bool {
    let ([Expr::Column(key)], [order]) = (&plan.group_by[..], &plan.order[..]) else {
        return false;
    };
    if !matches!(&order.expr, Expr::Column(name) if name == key)
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || crate::executor::sort::alias_expr(&order.expr, &plan.projection).is_some()
    {
        return false;
    }
    let reference = crate::sql::ColumnIdentifierPath::reference_field_key(key);
    let mut matching = plan.projection.iter().filter(|item| {
        crate::sql::ColumnIdentifierPath::stored_field_key(&item.output_name()) == reference
    });
    matches!(
        matching.next(),
        Some(SelectItem::Column { name, alias: None }) if name == key
    ) && matching.next().is_none()
}

#[cfg(test)]
#[path = "typed/star_tests.rs"]
mod star_tests;

#[cfg(test)]
#[path = "typed/star_groups_tests.rs"]
mod star_groups_tests;

#[cfg(test)]
#[path = "typed/integer_kernel_tests.rs"]
mod integer_kernel_tests;

#[cfg(test)]
fn fold_sum(batch: &TypedBatch, controls: &QueryExecutionControls) -> Result<Value, QueryError> {
    let mut state = State::new("sum").expect("SUM state");
    consume(&mut state, Some(0), batch, controls)?;
    state.finish()
}

#[cfg(test)]
mod tests;
#[cfg(test)]
use tests::try_execute;

#[cfg(test)]
mod boolean_tests;

#[cfg(test)]
mod grouped_tests;

#[cfg(test)]
mod having_tests;

#[cfg(test)]
mod having_key_tests;

#[cfg(test)]
mod session_filter_tests;

#[cfg(test)]
mod star_constant_tests;

#[cfg(test)]
mod star_decline_tests;

#[cfg(test)]
mod encoded_tests;

#[cfg(test)]
mod fallback_tests;

#[cfg(test)]
mod null_safe_tests;

#[cfg(test)]
mod vector_tests;

#[cfg(test)]
mod expression_sql_tests;

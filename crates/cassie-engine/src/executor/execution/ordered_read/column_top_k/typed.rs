//! Bounded Top-K over the authoritative typed column-vector source.
//!
//! This path scans the complete source without pruning. The vector reader
//! validates every requested field, including rows discarded by the heap.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::mem::size_of;
use std::sync::Arc;

use crate::app::{Cassie, CassieSession};
use crate::catalog::FunctionMeta;
use crate::executor::batch::BatchRow;
use crate::executor::scan::TypedScanStream;
use crate::executor::typed_batch::{Cell, TypedBatch};
use crate::executor::QueryError;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, NullsOrder, SelectItem, SortDirection};
use crate::types::{ColumnName, DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};

use super::super::check_timeout;

pub(crate) fn try_execute(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    functions: &std::collections::HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(spec) = eligible_spec(cassie, session, plan, params, controls)? else {
        return Ok(None);
    };
    if spec.limit == 0 {
        return Ok(Some(Vec::new()));
    }

    // Heap backing grows only as rows arrive. A large finite window over a
    // small source must not reserve its theoretical maximum.
    let mut heap_memory = controls.reserve_query_memory(size_of::<Vec<Candidate>>())?;
    let mut top = BinaryHeap::new();

    let Some(mut stream) = TypedScanStream::open_authoritative(
        cassie,
        session,
        spec.collection,
        &spec.scan_fields,
        cassie_storage::adapter::RowTraversal::CompleteSource,
        controls,
    )?
    else {
        return Ok(None);
    };

    while let Some(mut batch) =
        stream.next_batch_bounded(crate::executor::batch::DEFAULT_BATCH_SIZE)?
    {
        check_timeout(controls)?;
        if let Some(filter) = &spec.filter {
            batch = batch.filter(controls, filter, params, functions, session)?;
        }
        if batch.len() == 0 {
            continue;
        }
        let order_index = batch
            .column_index(spec.order_column)
            .ok_or_else(|| QueryError::General("validated ORDER BY field missing".to_owned()))?;
        let identity_index = batch
            .column_index(crate::types::row_identity::ROW_IDENTITY_COLUMN)
            .ok_or_else(|| QueryError::General("validated row identity missing".to_owned()))?;
        let context = CandidateBatchContext {
            order_index,
            identity_index,
            spec: &spec,
            params,
            functions,
            session,
            controls,
        };
        retain_batch_candidates(&mut top, &batch, &context, &mut heap_memory)?;
    }
    check_timeout(controls)?;
    let rows = finish(top, &spec, controls, heap_memory)?;
    controls.record_column_vector_top_k();
    cassie
        .runtime
        .record_read_path_column_vector_top_k(spec.collection, rows.len());
    Ok(Some(rows))
}

pub(crate) fn eligible_for_explain(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    Ok(eligible_spec(cassie, session, plan, params, controls)?.is_some())
}

struct Spec<'a> {
    collection: &'a str,
    order_column: &'a str,
    direction: SortDirection,
    nulls: Option<NullsOrder>,
    projection: &'a [SelectItem],
    filter: Option<&'a Expr>,
    scan_fields: Vec<String>,
    limit: usize,
    offset: usize,
    top_needed: usize,
}

fn eligible_spec<'a>(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &'a LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<Spec<'a>>, QueryError> {
    if super::super::super::order_alias_shadow::order_alias_shadows_source(cassie, plan) {
        return Ok(None);
    }
    if !simple_plan_shape(plan) {
        return Ok(None);
    }
    let Some(collection) = crate::sql::physical_collection(&plan.source) else {
        return Ok(None);
    };
    if !column_source_without_overlay(cassie, session, collection) {
        return Ok(None);
    }
    let Some((limit, offset, top_needed)) = finite_window(plan) else {
        return Ok(None);
    };
    let Expr::Column(order_column) = &plan.order[0].expr else {
        return Ok(None);
    };
    if crate::types::row_identity::is_row_identity_column(order_column) {
        return Ok(None);
    }

    let (schema, _schema_memory) = cassie
        .catalog
        .clone_schema_with_controls(collection, controls)?;
    let Some(schema) = schema else {
        return Ok(None);
    };
    if !supported_rank_type(&schema, order_column) {
        return Ok(None);
    }
    let carrier_floor = mul(
        crate::executor::batch::DEFAULT_BATCH_SIZE,
        size_of::<Value>(),
    )?;
    if controls
        .query_memory_budget_bytes
        .saturating_sub(controls.current_query_memory_bytes())
        < carrier_floor
    {
        return Ok(None);
    }
    let Some(scan_fields) = ordered_scan_fields(plan, &schema, order_column, params) else {
        return Ok(None);
    };
    if has_covering_column_route(cassie, collection, &schema, &scan_fields) {
        return Ok(None);
    }
    Ok(Some(Spec {
        collection,
        order_column,
        direction: plan.order[0].direction.clone(),
        nulls: plan.order[0].nulls,
        projection: &plan.projection,
        filter: plan.filter.as_ref(),
        scan_fields,
        limit,
        offset,
        top_needed,
    }))
}

fn simple_plan_shape(plan: &LogicalPlan) -> bool {
    plan.command.is_none()
        && plan.ctes.is_empty()
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.group_by.is_empty()
        && plan.having.is_none()
        && plan.set.is_none()
        && plan.order.len() == 1
        && !plan.projection.is_empty()
        && plan
            .projection
            .iter()
            .all(|item| matches!(item, SelectItem::Column { .. }))
}

fn column_source_without_overlay(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
) -> bool {
    cassie
        .catalog
        .collection_storage_mode(collection)
        .is_some_and(crate::catalog::collections::CollectionStorageMode::uses_column_store_storage)
        && !session.is_some_and(|session| session.has_collection_changes(collection))
}

fn finite_window(plan: &LogicalPlan) -> Option<(usize, usize, usize)> {
    let limit = usize::try_from(plan.limit_value()?).ok()?;
    let offset = usize::try_from(plan.offset_value().unwrap_or(0)).ok()?;
    let top_needed = limit.checked_add(offset)?;
    Some((limit, offset, top_needed))
}

fn supported_rank_type(schema: &CollectionSchema, column: &str) -> bool {
    matches!(
        declared_field_type(schema, column),
        Some(
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Boolean
                | DataType::Text
                | DataType::Varchar { .. }
                | DataType::Name
                | DataType::Uuid
                | DataType::Date
                | DataType::Time
                | DataType::Timestamp
                | DataType::Extended(
                    crate::types::extended::ExtendedType::Real
                        | crate::types::extended::ExtendedType::Numeric(_)
                        | crate::types::extended::ExtendedType::Date
                        | crate::types::extended::ExtendedType::Time { .. }
                        | crate::types::extended::ExtendedType::TimeTz { .. }
                        | crate::types::extended::ExtendedType::Timestamp { .. }
                        | crate::types::extended::ExtendedType::TimestampTz { .. }
                )
        )
    )
}

fn ordered_scan_fields(
    plan: &LogicalPlan,
    schema: &CollectionSchema,
    order_column: &str,
    params: &[Value],
) -> Option<Vec<String>> {
    let mut fields = vec![crate::types::row_identity::ROW_IDENTITY_COLUMN.to_owned()];
    push_field(&mut fields, order_column);
    for item in &plan.projection {
        let SelectItem::Column { name, .. } = item else {
            return None;
        };
        if !crate::types::row_identity::is_identity_reference(name, schema.declares_id())
            && declared_field_type(schema, name).is_none()
        {
            return None;
        }
        push_field(&mut fields, name);
    }
    if let Some(filter) = &plan.filter {
        collect_columns(filter, &mut fields);
    }
    let filter_schema = typed_schema(schema);
    if plan.filter.as_ref().is_some_and(|filter| {
        crate::executor::typed_batch::capability::expression(filter, &filter_schema, params)
            == crate::executor::typed_batch::capability::Capability::ExistingUnsupported
    }) || !supported_scan_fields(schema, &fields)
    {
        return None;
    }
    Some(fields)
}

fn supported_scan_fields(schema: &CollectionSchema, fields: &[String]) -> bool {
    fields.iter().all(|name| {
        crate::types::row_identity::is_identity_reference(name, schema.declares_id())
            || declared_field_type(schema, name).is_some_and(|data_type| {
                cassie_executor::column_vector_eligibility::supports_type(&data_type)
            })
    })
}

fn has_covering_column_route(
    cassie: &Cassie,
    collection: &str,
    schema: &CollectionSchema,
    fields: &[String],
) -> bool {
    let selected = fields
        .iter()
        .filter(|field| {
            !crate::types::row_identity::is_identity_reference(field, schema.declares_id())
        })
        .cloned()
        .collect::<Vec<_>>();
    crate::executor::scan::has_covering_column_index(cassie, collection, &selected)
}

fn declared_field_type(schema: &CollectionSchema, name: &str) -> Option<DataType> {
    let reference = crate::sql::ColumnIdentifierPath::reference_field_key(name);
    schema
        .fields
        .iter()
        .find(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == reference)
        .map(|field| field.data_type.clone())
}

fn typed_schema(schema: &CollectionSchema) -> Vec<(ColumnName, DataType)> {
    let mut fields = schema
        .fields
        .iter()
        .map(|field| (ColumnName::from(&field.name), field.data_type.clone()))
        .collect::<Vec<_>>();
    if !fields
        .iter()
        .any(|(name, _)| crate::types::row_identity::is_row_identity_column(name))
    {
        fields.push((
            crate::types::row_identity::ROW_IDENTITY_COLUMN.into(),
            DataType::Text,
        ));
    }
    fields
}

fn push_field(fields: &mut Vec<String>, field: &str) {
    if !fields.iter().any(|existing| existing == field) {
        fields.push(field.to_owned());
    }
}

fn collect_columns(expression: &Expr, fields: &mut Vec<String>) {
    if let Expr::Column(name) = expression {
        push_field(fields, name);
    }
    expression.for_each_child(|child| collect_columns(child, fields));
}

struct Candidate {
    row: BatchRow,
    order_value: Value,
    identity: String,
    direction: SortDirection,
    nulls: Option<NullsOrder>,
}

impl Candidate {
    fn compare(&self, other: &Self) -> Ordering {
        compare_candidate_parts(
            &self.order_value,
            &self.identity,
            other,
            &self.direction,
            self.nulls,
        )
    }
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.compare(other) == Ordering::Equal
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(other)
    }
}

fn compare_order_values(
    left: &Value,
    right: &Value,
    direction: &SortDirection,
    nulls: Option<NullsOrder>,
) -> Ordering {
    let left_null = matches!(left, Value::Null);
    let right_null = matches!(right, Value::Null);
    if left_null != right_null {
        let nulls = nulls.unwrap_or(match direction {
            SortDirection::Asc => NullsOrder::Last,
            SortDirection::Desc => NullsOrder::First,
        });
        return match (left_null, nulls) {
            (true, NullsOrder::First) | (false, NullsOrder::Last) => Ordering::Less,
            (true, NullsOrder::Last) | (false, NullsOrder::First) => Ordering::Greater,
        };
    }
    let order = super::super::super::compare_query_values(left, right);
    match direction {
        SortDirection::Asc => order,
        SortDirection::Desc => order.reverse(),
    }
}

fn compare_candidate_parts(
    order_value: &Value,
    identity: &str,
    other: &Candidate,
    direction: &SortDirection,
    nulls: Option<NullsOrder>,
) -> Ordering {
    compare_order_values(order_value, &other.order_value, direction, nulls)
        .then_with(|| identity.cmp(&other.identity))
}

struct CandidateBatchContext<'a, 'plan> {
    order_index: usize,
    identity_index: usize,
    spec: &'a Spec<'plan>,
    params: &'a [Value],
    functions: &'a std::collections::HashMap<String, FunctionMeta>,
    session: Option<&'a CassieSession>,
    controls: &'a QueryExecutionControls,
}

fn retain_batch_candidates(
    top: &mut BinaryHeap<Candidate>,
    input: &TypedBatch,
    context: &CandidateBatchContext<'_, '_>,
    heap_memory: &mut QueryMemoryReservation,
) -> Result<(), QueryError> {
    let mut projected = None;
    for lane in 0..input.len() {
        context.controls.check_interruption()?;
        let order_value = input.cell(context.order_index, lane)?.to_owned();
        let identity_cell = input.cell(context.identity_index, lane)?;
        let identity = identity_text(identity_cell)?;
        if !candidate_would_enter(top, &order_value, identity, context.spec) {
            continue;
        }
        if projected.is_none() {
            projected = Some(input.project(
                context.controls,
                context.spec.projection,
                context.params,
                context.functions,
                context.session,
            )?);
        }
        let projected = projected
            .as_ref()
            .expect("projection initialized for winner");
        let candidate = materialize_candidate(input, projected, lane, context)?;
        retain_candidate(top, candidate, context.spec.top_needed, heap_memory)?;
    }
    Ok(())
}

fn identity_text(cell: Cell<'_>) -> Result<&str, QueryError> {
    match cell {
        Cell::Text(identity) => Ok(identity),
        Cell::Scalar(Value::String(identity)) => Ok(identity.as_str()),
        _ => Err(QueryError::General("row identity is not text".to_owned())),
    }
}

fn candidate_would_enter(
    top: &BinaryHeap<Candidate>,
    order_value: &Value,
    identity: &str,
    spec: &Spec<'_>,
) -> bool {
    top.len() < spec.top_needed
        || top.peek().is_some_and(|worst| {
            compare_candidate_parts(order_value, identity, worst, &spec.direction, spec.nulls)
                == Ordering::Less
        })
}

fn materialize_candidate(
    input: &TypedBatch,
    projected: &TypedBatch,
    lane: usize,
    context: &CandidateBatchContext<'_, '_>,
) -> Result<Candidate, QueryError> {
    let order_cell = input.cell(context.order_index, lane)?;
    let identity_cell = input.cell(context.identity_index, lane)?;
    let row_memory =
        candidate_memory(projected, lane, order_cell, identity_cell, context.controls)?;
    let Value::String(identity) = identity_cell.to_owned() else {
        return Err(QueryError::General("row identity is not text".to_owned()));
    };
    let order_value = order_cell.to_owned();
    let mut values = Vec::with_capacity(projected.schema().len());
    let mut row_types = Vec::with_capacity(projected.schema().len());
    for (column, (name, data_type)) in projected.schema().iter().enumerate() {
        values.push((name.clone(), projected.cell(column, lane)?.to_owned()));
        row_types.push(data_type.clone());
    }
    let mut row = BatchRow::from_projected_values(values);
    row.set_data_types(Arc::new(row_types));
    row = row.with_query_memory(Some(Arc::new(row_memory)));
    Ok(Candidate {
        row,
        order_value,
        identity,
        direction: context.spec.direction.clone(),
        nulls: context.spec.nulls,
    })
}

fn candidate_memory(
    projected: &TypedBatch,
    lane: usize,
    order_cell: Cell<'_>,
    identity_cell: Cell<'_>,
    controls: &QueryExecutionControls,
) -> Result<QueryMemoryReservation, QueryError> {
    let mut bytes = add(
        size_of::<Candidate>() + size_of::<BatchRow>(),
        add(
            mul(projected.schema().len(), size_of::<(ColumnName, Value)>())?,
            add(
                mul(projected.schema().len(), size_of::<DataType>())?,
                size_of::<Vec<DataType>>()
                    + size_of::<QueryMemoryReservation>()
                    + 4 * size_of::<usize>(),
            )?,
        )?,
    )?;
    bytes = add(
        bytes,
        crate::executor::typed_batch::scalar::cell_heap(order_cell)?,
    )?;
    bytes = add(
        bytes,
        crate::executor::typed_batch::scalar::cell_heap(identity_cell)?,
    )?;
    for (column, (name, data_type)) in projected.schema().iter().enumerate() {
        bytes = add(bytes, add(name.len(), data_type_clone_bytes(data_type)?)?)?;
        bytes = add(
            bytes,
            crate::executor::typed_batch::scalar::cell_heap(projected.cell(column, lane)?)?,
        )?;
    }
    Ok(controls.reserve_query_memory(bytes)?)
}

fn retain_candidate(
    top: &mut BinaryHeap<Candidate>,
    candidate: Candidate,
    top_needed: usize,
    heap_memory: &mut QueryMemoryReservation,
) -> Result<(), QueryError> {
    if top.len() < top_needed {
        grow_heap(top, heap_memory, top_needed)?;
    } else {
        top.pop();
    }
    top.push(candidate);
    Ok(())
}

fn grow_heap(
    top: &mut BinaryHeap<Candidate>,
    memory: &mut QueryMemoryReservation,
    top_needed: usize,
) -> Result<(), QueryError> {
    if top.len() < top.capacity() {
        return Ok(());
    }
    let old_capacity = top.capacity();
    let target = if old_capacity == 0 {
        1
    } else {
        old_capacity.saturating_mul(2).min(top_needed)
    };
    let additional = target.saturating_sub(old_capacity);
    memory.try_grow(mul(additional, size_of::<Candidate>())?)?;
    top.try_reserve_exact(additional).map_err(|error| {
        cassie_runtime::CassieError::ResourceLimit(format!(
            "unable to retain ordered top-k heap: {error}"
        ))
        .into()
    })
}

fn finish(
    top: BinaryHeap<Candidate>,
    spec: &Spec<'_>,
    controls: &QueryExecutionControls,
    _heap_memory: QueryMemoryReservation,
) -> Result<Vec<BatchRow>, QueryError> {
    let mut ranked = top.into_vec();
    ranked.sort_unstable();
    let output_len = ranked.len().saturating_sub(spec.offset).min(spec.limit);
    if output_len > controls.max_result_rows {
        return Err(cassie_runtime::CassieError::ResourceLimit(format!(
            "query result row limit exceeded: {output_len} > {}",
            controls.max_result_rows
        ))
        .into());
    }
    let output_memory = controls.reserve_query_memory(add(
        mul(output_len, size_of::<BatchRow>())?,
        size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>(),
    )?)?;
    let operator_memory = Arc::new(output_memory);
    let mut rows = Vec::new();
    rows.try_reserve_exact(output_len).map_err(|error| {
        cassie_runtime::CassieError::ResourceLimit(format!(
            "unable to retain ordered query output: {error}"
        ))
    })?;
    for mut candidate in ranked.into_iter().skip(spec.offset).take(spec.limit) {
        check_timeout(controls)?;
        candidate
            .row
            .attach_operator_memory(controls, Arc::clone(&operator_memory))?;
        rows.push(candidate.row);
    }
    check_timeout(controls)?;
    Ok(rows)
}

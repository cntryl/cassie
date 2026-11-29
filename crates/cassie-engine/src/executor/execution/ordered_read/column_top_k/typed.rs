//! Bounded Top-K over the authoritative typed column-vector source.
//!
//! This path scans the complete source without pruning. The vector reader
//! validates every requested field, including rows discarded by the heap.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::mem::size_of;
use std::sync::Arc;

use crate::app::{Cassie, CassieSession};
use crate::catalog::{CollectionSchema, FunctionMeta};
use crate::executor::QueryError;
use crate::executor::batch::BatchRow;
use crate::executor::retained_memory::{add, data_type_clone_bytes, mul};
use crate::executor::scan::TypedScanStream;
use crate::executor::typed_batch::{Cell, TypedBatch};
use crate::planner::logical::LogicalPlan;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::ast::{Expr, NullsOrder, SelectItem, SortDirection};
use crate::types::{DataType, Value};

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
        crate::midge::adapter::RowTraversal::CompleteSource,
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
        retain_batch_candidates(
            &mut top,
            &batch,
            order_index,
            identity_index,
            &spec,
            params,
            functions,
            session,
            controls,
            &mut heap_memory,
        )?;
    }
    check_timeout(controls)?;
    let rows = finish(top, &spec, controls, heap_memory)?;
    cassie
        .runtime
        .record_read_path_column_vector_top_k(spec.collection, rows.len());
    Ok(Some(rows))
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
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
        || plan.order.len() != 1
        || plan.projection.is_empty()
        || plan
            .projection
            .iter()
            .any(|item| !matches!(item, SelectItem::Column { .. }))
    {
        return Ok(None);
    }
    let Some(collection) = crate::sql::physical_collection(&plan.source) else {
        return Ok(None);
    };
    if !cassie
        .catalog
        .collection_storage_mode(collection)
        .is_some_and(crate::catalog::collections::CollectionStorageMode::uses_column_store_storage)
    {
        return Ok(None);
    }
    if session.is_some_and(|session| session.has_collection_changes(collection)) {
        // Keep staged overwrite/delete ordering on the established route until
        // its complete source parity is covered by a focused probe.
        return Ok(None);
    }
    let Some(limit_value) = plan.limit_value() else {
        return Ok(None);
    };
    if limit_value < 0 {
        return Ok(None);
    }
    let offset_value = plan.offset_value().unwrap_or(0);
    if offset_value < 0 {
        return Ok(None);
    }
    let (Some(limit), Some(offset)) = (
        usize::try_from(limit_value).ok(),
        usize::try_from(offset_value).ok(),
    ) else {
        return Ok(None);
    };
    let Some(top_needed) = limit.checked_add(offset) else {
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
    let Some(order_type) = declared_field_type(&schema, order_column) else {
        return Ok(None);
    };
    if !matches!(
        order_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float | DataType::Boolean
    ) {
        return Ok(None);
    }

    let mut scan_fields = Vec::new();
    push_field(
        &mut scan_fields,
        crate::types::row_identity::ROW_IDENTITY_COLUMN,
    );
    push_field(&mut scan_fields, order_column);
    for item in &plan.projection {
        if let SelectItem::Column { name, .. } = item {
            if !crate::types::row_identity::is_identity_reference(name, schema.declares_id())
                && declared_field_type(&schema, name).is_none()
            {
                return Ok(None);
            }
            push_field(&mut scan_fields, name);
        }
    }
    if let Some(filter) = &plan.filter {
        collect_columns(filter, &mut scan_fields);
    }
    let filter_schema = typed_schema(&schema);
    if plan.filter.as_ref().is_some_and(|filter| {
        crate::executor::typed_batch::capability::expression(filter, &filter_schema, params)
            != crate::executor::typed_batch::capability::Capability::NativeTyped
    }) {
        return Ok(None);
    }
    if scan_fields.iter().any(|name| {
        if crate::types::row_identity::is_identity_reference(name, schema.declares_id()) {
            return false;
        }
        declared_field_type(&schema, name).is_none_or(|data_type| {
            !crate::executor::typed_batch::column_vector_eligibility::supports_type(&data_type)
        })
    }) {
        return Ok(None);
    }

    // Preserve the existing covering-column route before opening this source.
    let selected_fields = scan_fields
        .iter()
        .filter(|field| {
            !crate::types::row_identity::is_identity_reference(field, schema.declares_id())
        })
        .cloned()
        .collect::<Vec<_>>();
    if crate::executor::scan::has_covering_column_index(cassie, collection, &selected_fields) {
        return Ok(None);
    }

    Ok(Some(Spec {
        collection,
        order_column,
        direction: plan.order[0].direction.clone(),
        nulls: plan.order[0].nulls.clone(),
        projection: &plan.projection,
        filter: plan.filter.as_ref(),
        scan_fields,
        limit,
        offset,
        top_needed,
    }))
}

fn declared_field_type(schema: &CollectionSchema, name: &str) -> Option<DataType> {
    let reference = crate::sql::ColumnIdentifierPath::reference_field_key(name);
    schema
        .fields
        .iter()
        .find(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == reference)
        .map(|field| field.data_type.clone())
}

fn typed_schema(schema: &CollectionSchema) -> Vec<(String, DataType)> {
    let mut fields = schema
        .fields
        .iter()
        .map(|field| (field.name.clone(), field.data_type.clone()))
        .collect::<Vec<_>>();
    if !fields
        .iter()
        .any(|(name, _)| crate::types::row_identity::is_row_identity_column(name))
    {
        fields.push((
            crate::types::row_identity::ROW_IDENTITY_COLUMN.to_owned(),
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

fn retain_batch_candidates(
    top: &mut BinaryHeap<Candidate>,
    input: &TypedBatch,
    order_index: usize,
    identity_index: usize,
    spec: &Spec<'_>,
    params: &[Value],
    functions: &std::collections::HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
    heap_memory: &mut QueryMemoryReservation,
) -> Result<(), QueryError> {
    let mut projected = None;
    for lane in 0..input.len() {
        check_timeout(controls)?;
        let order_cell = input.cell(order_index, lane)?;
        let order_value = order_cell.to_owned();
        let identity_cell = input.cell(identity_index, lane)?;
        let identity_cell_bytes = crate::executor::typed_batch::scalar::cell_heap(identity_cell)?;
        let identity = match identity_cell {
            Cell::Text(identity) => identity,
            Cell::Scalar(Value::String(identity)) => identity.as_str(),
            _ => return Err(QueryError::General("row identity is not text".to_owned())),
        };
        if top.len() == spec.top_needed
            && top.peek().is_some_and(|worst| {
                compare_candidate_parts(
                    &order_value,
                    identity,
                    worst,
                    &spec.direction,
                    spec.nulls.clone(),
                ) != Ordering::Less
            })
        {
            continue;
        }
        if projected.is_none() {
            projected =
                Some(input.project(controls, spec.projection, params, functions, session)?);
        }
        let projected = projected
            .as_ref()
            .expect("projection initialized for winner");
        let order_bytes = crate::executor::typed_batch::scalar::cell_heap(order_cell)?;
        let mut row_bytes = add(
            size_of::<Candidate>() + size_of::<BatchRow>(),
            add(
                mul(projected.schema().len(), size_of::<(String, Value)>())?,
                add(
                    mul(projected.schema().len(), size_of::<DataType>())?,
                    add(
                        add(identity_cell_bytes, order_bytes)?,
                        size_of::<Vec<DataType>>()
                            + size_of::<QueryMemoryReservation>()
                            + 4 * size_of::<usize>(),
                    )?,
                )?,
            )?,
        )?;
        for (column, (name, data_type)) in projected.schema().iter().enumerate() {
            row_bytes = add(
                row_bytes,
                add(name.len(), data_type_clone_bytes(data_type)?)?,
            )?;
            row_bytes = add(
                row_bytes,
                crate::executor::typed_batch::scalar::cell_heap(projected.cell(column, lane)?)?,
            )?;
        }
        let row_memory = controls.reserve_query_memory(row_bytes)?;
        let identity_value = identity_cell.to_owned();
        let Value::String(identity) = identity_value else {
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
        let candidate = Candidate {
            row,
            order_value,
            identity,
            direction: spec.direction.clone(),
            nulls: spec.nulls.clone(),
        };
        if top.len() < spec.top_needed {
            grow_heap(top, heap_memory, spec.top_needed)?;
            top.push(candidate);
        } else {
            top.pop();
            top.push(candidate);
        }
    }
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
        crate::app::CassieError::ResourceLimit(format!(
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
        return Err(crate::app::CassieError::ResourceLimit(format!(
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
        crate::app::CassieError::ResourceLimit(format!(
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

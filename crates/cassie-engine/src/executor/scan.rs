use crate::app::{Cassie, CassieSession, SessionRowCursor};
use crate::executor::batch::{Batch, BatchRow, BatchStream, DEFAULT_BATCH_SIZE};
use crate::executor::QueryError;
use crate::runtime::column_batch_metrics::ColumnBatchScanMetrics;
use crate::types::{ColumnName, DataType, Value, Vector};
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;
use cassie_storage::adapter::RowFilter;
use cassie_storage::adapter::{
    ColumnBatchScanDecision, ColumnBatchScanFilter, ControlledColumnBatchScanRequest, DocumentRef,
    RowDecode,
};
use std::sync::Arc;
use std::time::Duration;

use cassie_executor::scan::character_arrays;
mod column_index;
#[doc(hidden)]
pub mod composite_arrays;
mod controlled_source;
use cassie_executor::scan::enum_values;
pub(crate) use character_arrays::{
    hydrate_row as hydrate_character_arrays, hydrate_value as hydrate_character_array_value,
};
pub(crate) use column_index::{column_index_use, has_covering_column_index, ColumnIndexUse};
pub(crate) use composite_arrays::element_descriptor as composite_array_descriptor;
#[doc(hidden)]
pub use composite_arrays::from_text as composite_array_from_text;
#[doc(hidden)]
pub use composite_arrays::typed_records as composite_array_records;
mod conversion;
pub(crate) use conversion::{
    identifier_scratch_bytes, own_document, own_payload, own_proven_document,
};
mod field_lookup;
mod ordered_projection_accounting;
mod row_template;
pub(crate) use row_template::RowTemplate;
mod stream_open;
mod typed;
pub(crate) use field_lookup::field_data_type;
#[cfg(test)]
pub(crate) use stream_open::projected_scan_stream;
pub(crate) use stream_open::{projected_scan_stream_with_traversal, visit_complete_full_rows};

pub(crate) use typed::{PartitionBatches, PartitionedScan, Partitioning, TypedScanStream};

pub(crate) use ordered_projection_accounting::ordered_projection_shape;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScanTimings {
    pub(crate) scan: Duration,
    pub(crate) row_decode: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProjectedDocumentFilter {
    pub(crate) field: String,
    pub(crate) value: Value,
}

pub(crate) struct ProjectedScanStream<'a> {
    cassie: &'a Cassie,
    cursor: SessionRowCursor,
    rows: RowTemplate,
    _rows_memory: QueryMemoryReservation,
    page_size: controlled_source::PageSize,
    controls: &'a QueryExecutionControls,
    remaining: usize,
    previous_page_memory: Option<QueryMemoryReservation>,
}

impl BatchStream for ProjectedScanStream<'_> {
    fn next_batch(&mut self) -> Result<Option<Batch>, QueryError> {
        self.next_bounded_batch(DEFAULT_BATCH_SIZE)
    }
}

impl ProjectedScanStream<'_> {
    fn next_bounded_batch(&mut self, max_rows: usize) -> Result<Option<Batch>, QueryError> {
        self.previous_page_memory = None;
        if self.remaining == 0 {
            return Ok(None);
        }
        let batch_size = self.remaining.min(self.page_size.rows()).min(max_rows);
        let accounted_documents = self
            .cursor
            .next_accounted_documents(&self.cassie.midge, batch_size, self.controls)
            .map_err(|error| controlled_storage_error(self.cassie, self.controls, error))?;
        if accounted_documents.is_empty() {
            return Ok(None);
        }
        self.remaining = self.remaining.saturating_sub(accounted_documents.len());
        let _input_memory = self
            .controls
            .reserve_query_memory(std::mem::size_of::<conversion::InputBatch>())?;
        let page = conversion::InputBatch::Accounted(accounted_documents);
        self.page_size.observe(&page, self.controls);
        // The opener recorded this scan as serial.
        let converted = conversion::convert(
            self.cassie,
            vec![page],
            &conversion::Request {
                rows: &self.rows,
                filter: None,
                controls: self.controls,
                parallel: false,
                #[cfg(test)]
                after_row: None,
            },
            &mut conversion::ConversionReport::default(),
        )?;
        self.previous_page_memory = Some(converted.memory);
        Ok(converted.batches.into_iter().next())
    }

    pub(crate) fn next_retained_row(&mut self) -> Result<Option<BatchRow>, QueryError> {
        self.next_retained_row_with_backing(|_| Ok(0))
    }

    pub(crate) fn next_retained_row_with_lookup(&mut self) -> Result<Option<BatchRow>, QueryError> {
        self.next_retained_row_with_backing(BatchRow::pending_lookup_bytes)
    }

    fn next_retained_row_with_backing(
        &mut self,
        extra_bytes: impl FnOnce(&BatchRow) -> Result<usize, CassieError>,
    ) -> Result<Option<BatchRow>, QueryError> {
        let Some(mut batch) = self.next_bounded_batch(1)? else {
            return Ok(None);
        };
        debug_assert!(batch.len() <= 1);
        let Some(row) = batch.last() else {
            return Ok(None);
        };
        let retained = cassie_runtime::memory::retained::add(
            extra_bytes(row)?,
            std::mem::size_of::<QueryMemoryReservation>() + 2 * std::mem::size_of::<usize>(),
        )?;
        // On denial the row drops before the conversion owner in the stream.
        self.previous_page_memory
            .as_mut()
            .expect("converted source row has an owner")
            .try_grow(retained)?;
        let row = batch.pop().expect("one converted source row");
        let memory = self
            .previous_page_memory
            .take()
            .expect("admitted converted source row");
        Ok(Some(
            row.with_query_memory(Some(std::sync::Arc::new(memory))),
        ))
    }
}

pub(crate) fn collect_projected_stream_rows(
    stream: &mut ProjectedScanStream<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, crate::executor::QueryError> {
    let (rows, memory) = crate::executor::batch::collect_batch_stream_accounted(stream, controls)?;
    stream
        .cassie
        .runtime
        .record_statement_storage_access(controls, "data", false, true);
    drop(memory);
    Ok(rows)
}

pub(crate) fn scan(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    scan_limit(cassie, session, collection, None, controls)
}

pub(crate) fn scan_limit(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    limit: Option<usize>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    let (batches, _memory) = scan_limit_retained(cassie, session, collection, limit, controls)?;
    Ok(batches)
}

/// Keeps the existing full-conversion admission alive for a consuming bounded operator.
pub(crate) fn scan_limit_retained(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    limit: Option<usize>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<Batch>, QueryMemoryReservation), crate::executor::QueryError> {
    scan_limit_retained_with_traversal(
        cassie,
        session,
        collection,
        limit,
        cassie_storage::adapter::RowTraversal::from_limit(limit),
        None,
        controls,
    )
}

/// Reads a collection's rows, whole or with only the declared fields `reads` accepts.
pub(crate) fn scan_limit_retained_with_traversal(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    limit: Option<usize>,
    traversal: cassie_storage::adapter::RowTraversal<'_>,
    reads: Option<&dyn Fn(&str) -> bool>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<Batch>, QueryMemoryReservation), crate::executor::QueryError> {
    let schema = cassie.catalog.get_schema(collection);
    let pruned = schema
        .as_ref()
        .zip(reads)
        .filter(|(schema, _)| !schema.fields.is_empty())
        .map(|(schema, reads)| RowTemplate::declared(schema, reads));
    let decode = pruned.as_ref().map_or(RowDecode::Full, |rows| {
        RowDecode::ProjectedHistorical(rows.stored_fields())
    });
    let rows = pruned.unwrap_or_else(|| RowTemplate::whole(schema.as_ref()));
    if let Some(cursor) = cassie
        .open_session_row_cursor_with_traversal(session, collection, decode, traversal, controls)
        .map_err(|error| controlled_storage_error(cassie, controls, error))?
    {
        let converted = controlled_source::read_rows(
            cassie,
            cursor,
            limit,
            &conversion::Request {
                rows: &rows,
                filter: None,
                controls,
                parallel: !uses_controlled_row_scan(cassie, collection),
                #[cfg(test)]
                after_row: None,
            },
        )?;
        cassie
            .runtime
            .record_statement_storage_access(controls, "data", false, true);
        if !matches!(traversal, cassie_storage::adapter::RowTraversal::Named(_)) {
            record_collection_scan(cassie, collection, schema.as_ref(), &converted.batches);
        }
        return Ok((converted.batches, converted.memory));
    }

    let document_batches = cassie
        .scan_documents_batched_for_session_limit(session, collection, DEFAULT_BATCH_SIZE, limit)
        .map_err(|error| {
            cassie
                .runtime
                .record_statement_storage_access(controls, "data", false, false);
            crate::executor::QueryError::General(error.to_string())
        })?;
    cassie
        .runtime
        .record_statement_storage_access(controls, "data", false, true);

    let converted = conversion::convert_owned(
        cassie,
        document_batches,
        &conversion::Request {
            rows: &rows,
            filter: None,
            controls,
            parallel: true,
            #[cfg(test)]
            after_row: None,
        },
    )?;
    record_collection_scan(cassie, collection, schema.as_ref(), &converted.batches);

    Ok((converted.batches, converted.memory))
}

fn record_collection_scan(
    cassie: &Cassie,
    collection: &str,
    schema: Option<&CollectionSchema>,
    batches: &[Batch],
) {
    let rows = batches.iter().map(Vec::len).sum::<usize>();
    let fields = schema.map_or(0, |schema| schema.fields.len());
    cassie
        .runtime
        .record_read_path_collection_scan(collection, fields, rows);
}

pub(crate) fn uses_controlled_row_scan(cassie: &Cassie, collection: &str) -> bool {
    cassie.runtime.limits().parallel_scan_workers.max(1) == 1
        || cassie
            .catalog
            .collection_storage_mode(collection)
            .is_some_and(
                crate::catalog::collections::CollectionStorageMode::uses_column_store_storage,
            )
}

pub(crate) struct ProjectedFilteredScanRequest<'a> {
    pub(crate) collection: &'a str,
    pub(crate) fields: &'a [String],
    pub(crate) limit: Option<usize>,
    pub(crate) traversal: cassie_storage::adapter::RowTraversal<'a>,
    pub(crate) document_filter: Option<&'a ProjectedDocumentFilter>,
    pub(crate) column_filter: Option<&'a ColumnBatchScanFilter>,
    pub(crate) controls: &'a QueryExecutionControls,
}

pub(crate) struct EncodedProjectedScan {
    pub(crate) batches: Vec<Batch>,
    pub(crate) timings: ScanTimings,
}

pub(crate) fn scan_projected_filtered(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    request: &ProjectedFilteredScanRequest<'_>,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    scan_projected_filtered_with_timings(cassie, session, request).map(|(batches, _)| batches)
}

pub(crate) fn scan_projected_filtered_with_timings(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    request: &ProjectedFilteredScanRequest<'_>,
) -> Result<(Vec<Batch>, ScanTimings), crate::executor::QueryError> {
    let storage_filter = request
        .document_filter
        .and_then(row_filter_from_projected_filter);
    let has_session_changes =
        session.is_some_and(|session| session.has_collection_changes(request.collection));
    if !has_session_changes {
        if let Some(result) =
            try_controlled_column_batch_scan(cassie, request, storage_filter.as_ref())?
        {
            return Ok((result.batches, result.timings));
        }
    }
    if let Some(converted) = controlled_projected_row_fallback(cassie, session, request)? {
        let batches = converted.batches;
        if has_session_changes
            && has_covering_column_index(cassie, request.collection, request.fields)
        {
            let rows = batches.iter().map(Vec::len).sum::<usize>();
            cassie
                .runtime
                .record_column_batch_row_blob_fallback(rows, "session-changes");
        }
        cassie
            .runtime
            .record_statement_storage_access(request.controls, "data", false, true);
        drop(converted.memory);
        return Ok((batches, ScanTimings::default()));
    }
    let (document_batches, raw_timings) = cassie
        .scan_projected_documents_batched_for_session_with_filter_and_timings(
            session,
            request.collection,
            DEFAULT_BATCH_SIZE,
            request.fields,
            storage_filter.as_ref(),
            request.limit,
        )
        .map_err(|error| {
            cassie
                .runtime
                .record_statement_storage_access(request.controls, "data", false, false);
            crate::executor::QueryError::General(error.to_string())
        })?;
    cassie
        .runtime
        .record_statement_storage_access(request.controls, "data", false, true);

    let mut timings = ScanTimings {
        scan: raw_timings.scan,
        row_decode: raw_timings.row_decode,
    };
    let materialize_started = std::time::Instant::now();
    let schema = cassie.catalog.get_schema(request.collection);
    let converted = projected_document_batches_to_rows(
        cassie,
        document_batches,
        request.fields,
        request.document_filter,
        schema.as_ref(),
        request.controls,
    )?;
    let batches = converted.batches;
    if has_session_changes && has_covering_column_index(cassie, request.collection, request.fields)
    {
        let rows = batches.iter().map(Vec::len).sum::<usize>();
        cassie
            .runtime
            .record_column_batch_row_blob_fallback(rows, "session-changes");
    }
    timings.scan += materialize_started.elapsed();

    Ok((batches, timings))
}

pub(crate) fn try_controlled_column_batch_scan(
    cassie: &Cassie,
    request: &ProjectedFilteredScanRequest<'_>,
    storage_filter: Option<&RowFilter>,
) -> Result<Option<EncodedProjectedScan>, crate::executor::QueryError> {
    let storage_request = request.controls.storage_request();
    let outcome = cassie
        .midge
        .scan_column_batch_projected_rows_controlled(&ControlledColumnBatchScanRequest {
            collection: request.collection,
            batch_size: DEFAULT_BATCH_SIZE,
            fields: request.fields,
            filter: storage_filter,
            segment_filter: request.column_filter,
            limit: request.limit,
            controls: &storage_request,
        })
        .map_err(CassieError::from);
    match outcome {
        Ok(ColumnBatchScanDecision::Hit(outcome)) => {
            let query_memory = outcome.query_memory;
            cassie
                .runtime
                .record_statement_storage_access(request.controls, "data", false, true);
            let schema = cassie.catalog.get_schema(request.collection);
            let mut timings = ScanTimings {
                scan: outcome.timings.scan,
                row_decode: outcome.timings.row_decode,
            };
            let materialize_started = std::time::Instant::now();
            let converted = projected_document_batches_to_rows(
                cassie,
                outcome.batches,
                request.fields,
                request.document_filter,
                schema.as_ref(),
                request.controls,
            )?;
            let batches = converted.batches;
            timings.scan += materialize_started.elapsed();
            let rows = batches.iter().map(Vec::len).sum::<usize>();
            cassie
                .runtime
                .record_column_batch_scan(&ColumnBatchScanMetrics {
                    rows,
                    segments_read: outcome.segments_read,
                    chunks_read: outcome.chunks_read,
                    physical_bytes: outcome.physical_bytes,
                    logical_bytes: outcome.logical_bytes,
                    predicate_values: outcome.predicate_values,
                    candidate_rows: outcome.candidate_rows,
                    selected_rows: outcome.selected_rows,
                    materialized_values: outcome.materialized_values,
                    skipped_segments: outcome.skipped_segments,
                });
            drop(query_memory);
            Ok(Some(EncodedProjectedScan { batches, timings }))
        }
        Ok(ColumnBatchScanDecision::Fallback(reason)) => {
            record_column_batch_fallback(cassie, request, reason);
            Ok(None)
        }
        Err(
            error @ (CassieError::QueryCanceled
            | CassieError::DeadlineExceeded
            | CassieError::RestDeadlineExceeded
            | CassieError::ResourceLimit(_)),
        ) => Err(crate::executor::QueryError::from(error)),
        Err(error) => {
            cassie.runtime.record_column_batch_fallback("error");
            cassie
                .runtime
                .record_statement_storage_access(request.controls, "data", false, false);
            Err(crate::executor::QueryError::General(error.to_string()))
        }
    }
}

fn record_column_batch_fallback(
    cassie: &Cassie,
    request: &ProjectedFilteredScanRequest<'_>,
    reason: cassie_storage::adapter::ColumnBatchScanFallbackReason,
) {
    if !has_covering_column_index(cassie, request.collection, request.fields) {
        return;
    }
    if reason.is_decode_fallback() {
        cassie
            .runtime
            .record_column_batch_decode_fallback_with_reason(reason.as_str());
    } else {
        cassie.runtime.record_column_batch_fallback(reason.as_str());
    }
}

fn controlled_projected_row_fallback(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    request: &ProjectedFilteredScanRequest<'_>,
) -> Result<Option<conversion::ConvertedBatches>, crate::executor::QueryError> {
    let Some(mut cursor) = cassie
        .open_session_row_cursor_with_traversal(
            session,
            request.collection,
            RowDecode::ProjectedHistorical(request.fields.to_vec()),
            request.traversal,
            request.controls,
        )
        .map_err(|error| controlled_storage_error(cassie, request.controls, error))?
    else {
        return Ok(None);
    };
    if let Some(filter) = request.column_filter {
        cursor.set_column_pruning(&cassie.midge, filter);
    }
    let schema = cassie.catalog.get_schema(request.collection);
    controlled_source::read_rows(
        cassie,
        cursor,
        request.limit,
        &conversion::Request {
            rows: &RowTemplate::projected(request.fields, schema.as_ref()),
            filter: request.document_filter,
            controls: request.controls,
            parallel: !uses_controlled_row_scan(cassie, request.collection),
            #[cfg(test)]
            after_row: None,
        },
    )
    .map(Some)
}

fn controlled_storage_error(
    cassie: &Cassie,
    controls: &QueryExecutionControls,
    error: CassieError,
) -> crate::executor::QueryError {
    if !matches!(
        error,
        CassieError::QueryCanceled
            | CassieError::DeadlineExceeded
            | CassieError::RestDeadlineExceeded
            | CassieError::ResourceLimit(_)
            | CassieError::HeapDecodeMemoryBudget { .. }
    ) {
        cassie
            .runtime
            .record_statement_storage_access(controls, "data", false, false);
    }
    crate::executor::QueryError::from(error)
}

pub(crate) fn record_streamed_column_batch_fallback(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    projection: (&str, &[String]),
    rows: usize,
) {
    let (collection, fields) = projection;
    if session.is_some_and(|session| session.has_collection_changes(collection))
        && has_covering_column_index(cassie, collection, fields)
    {
        cassie
            .runtime
            .record_column_batch_row_blob_fallback(rows, "session-changes");
    }
}

fn row_filter_from_projected_filter(filter: &ProjectedDocumentFilter) -> Option<RowFilter> {
    Some(RowFilter {
        field: filter.field.clone(),
        value: value_to_json(&filter.value)?,
    })
}

fn value_to_json(value: &Value) -> Option<serde_json::Value> {
    match value {
        Value::Null => Some(serde_json::Value::Null),
        Value::Bool(value) => Some(serde_json::Value::Bool(*value)),
        Value::Int64(value) => Some(serde_json::Value::Number((*value).into())),
        Value::Float64(value) => {
            serde_json::Number::from_f64(*value).map(serde_json::Value::Number)
        }
        Value::String(value) => Some(serde_json::Value::String(value.clone())),
        Value::Typed(value) => Some(value.to_json()),
        Value::Vector(_) | Value::Json(_) => None,
        Value::Array(value) => Some(value.to_storage_json()),
    }
}

fn projected_document_batches_to_rows(
    cassie: &Cassie,
    document_batches: Vec<Vec<DocumentRef>>,
    fields: &[String],
    document_filter: Option<&ProjectedDocumentFilter>,
    schema: Option<&CollectionSchema>,
    controls: &QueryExecutionControls,
) -> Result<conversion::ConvertedBatches, QueryError> {
    conversion::convert_owned(
        cassie,
        document_batches,
        &conversion::Request {
            rows: &RowTemplate::projected(fields, schema),
            filter: document_filter,
            controls,
            parallel: true,
            #[cfg(test)]
            after_row: None,
        },
    )
}

/// Declares the types of a collection's rows when their values need them.
pub(crate) fn attach_types<'a>(
    rows: impl IntoIterator<Item = &'a mut BatchRow>,
    schema: Option<&CollectionSchema>,
) {
    if !schema.is_some_and(|schema| {
        schema
            .fields
            .iter()
            .any(|field| field.data_type.travels_with_rows())
    }) {
        return;
    }
    let mut last: Option<(Vec<ColumnName>, Arc<Vec<DataType>>)> = None;
    for row in rows {
        let names = last.as_ref().map(|(names, _)| names);
        let same = names.is_some_and(|names| {
            names.len() == row.entries().len()
                && names
                    .iter()
                    .zip(row.entries())
                    .all(|(name, (own, _))| name == own)
        });
        if !same {
            let types = row
                .entries()
                .iter()
                .map(|(name, _)| {
                    field_data_type(schema, name)
                        .cloned()
                        .unwrap_or(DataType::Null)
                })
                .collect::<Vec<_>>();
            let names = row.entries().iter().map(|(name, _)| name.clone()).collect();
            last = Some((names, Arc::new(types)));
        }
        if let Some((_, types)) = &last {
            row.set_data_types(Arc::clone(types));
        }
    }
}

fn projected_document_matches(
    payload: &serde_json::Value,
    filter: &ProjectedDocumentFilter,
) -> bool {
    payload
        .as_object()
        .and_then(|object| projected_field_value(object, &filter.field))
        .map(json_to_value)
        .is_some_and(|value| value == filter.value)
}

/// Reads a canonical SQL column reference from a document payload, preserving
/// exact matching for delimited final components.
pub(crate) fn projected_field_value<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Option<&'a serde_json::Value> {
    let column = crate::sql::ColumnIdentifierPath::parse(field).ok()?;
    object.get(field).or_else(|| {
        column
            .row_lookup_candidates()
            .iter()
            .find_map(|candidate| object.get(candidate))
    })
}

fn json_to_value(value: &serde_json::Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    if let Some(v) = value.as_str() {
        return Value::String(v.to_string());
    }
    if let Some(v) = value.as_bool() {
        return Value::Bool(v);
    }
    if let Some(v) = value.as_i64() {
        return Value::Int64(v);
    }
    if let Some(v) = value.as_u64().and_then(|v| i64::try_from(v).ok()) {
        return Value::Int64(v);
    }
    if let Some(v) = value.as_f64() {
        return Value::Float64(v);
    }
    Value::Json(value.clone())
}

/// The value of a `json` column. A number or truth value whose text is the one
/// of the plain value is that value, every other text is kept.
fn json_column_value(stored: &serde_json::Value) -> Value {
    let value = crate::types::json::read_stored(stored);
    let Value::Json(document @ (serde_json::Value::Number(_) | serde_json::Value::Bool(_))) =
        &value
    else {
        return value;
    };
    let plain = json_to_value(document);
    let written = document.to_string();
    let same_text = match &plain {
        Value::Bool(_) => true,
        Value::Int64(number) => number.to_string() == written,
        Value::Float64(number) => crate::types::float_text::format(*number) == written,
        _ => false,
    };
    if same_text {
        plain
    } else {
        value
    }
}

/// Like [`json_to_typed_value`] but a stored record that contradicts its column
/// type is a data-corruption error (`XX001`) instead of SQL NULL.
///
/// # Errors
/// Returns `XX001` when a stored record does not match its descriptor.
pub(crate) fn try_json_to_typed_value(
    value: &serde_json::Value,
    data_type: &DataType,
) -> Result<Value, CassieError> {
    if enum_values::is_enum_column(data_type) {
        return enum_values::from_storage(value, data_type);
    }
    if let Some(descriptor) = composite_arrays::element_descriptor(data_type) {
        return composite_arrays::from_storage(value, descriptor);
    }
    let DataType::Composite(descriptor) = data_type else {
        return Ok(json_to_typed_value(value, data_type));
    };
    if value.is_null() {
        return Ok(Value::Null);
    }
    crate::types::composite::record_from_storage_json(
        value,
        descriptor,
        &mut |field, field_type| {
            try_json_to_typed_value(field, field_type)
                .map_err(|error| crate::types::composite::StoredRecordError::new(error.to_string()))
        },
    )
    .map(|record| Value::Typed(crate::types::typed::TypedValue::Record(record)))
    .map_err(|error| {
        cassie_runtime::DiagnosticError::new("XX001", format!("corrupt stored value: {error}"))
            .into()
    })
}

pub(crate) fn json_to_typed_value(value: &serde_json::Value, data_type: &DataType) -> Value {
    if enum_values::is_enum_column(data_type) {
        return enum_values::from_storage(value, data_type).unwrap_or_else(|error| {
            tracing::error!(%error, "stored enum value does not match its column descriptor");
            Value::Null
        });
    }
    if matches!(data_type, DataType::Composite(_)) {
        // Row decoding already rejects mismatched composite documents; this
        // infallible entry point serves callers that cannot report an error.
        return try_json_to_typed_value(value, data_type).unwrap_or_else(|error| {
            tracing::error!(%error, "stored composite value does not match its column descriptor");
            Value::Null
        });
    }
    if let Some(descriptor) = composite_arrays::element_descriptor(data_type) {
        return composite_arrays::from_storage(value, descriptor).unwrap_or_else(|error| {
            tracing::error!(%error, "stored composite array does not match its column descriptor");
            Value::Null
        });
    }
    if let DataType::Array(element_type) = data_type {
        if value
            .as_object()
            .is_some_and(|object| object.contains_key("$cassie_array_v1"))
        {
            return crate::types::SqlArray::from_storage_json_typed(value, element_type)
                .map_or(Value::Null, Value::Array);
        }
        return crate::types::SqlArray::from_nested_json_typed(value, element_type)
            .map_or(Value::Null, Value::Array);
    }
    if *data_type == DataType::Json {
        return json_column_value(value);
    }
    if *data_type == DataType::Jsonb {
        return Value::Json(value.clone());
    }
    if let DataType::Extended(kind) = data_type {
        if let Ok(typed) = kind.from_json(value) {
            return Value::Typed(typed);
        }
    }
    if let Some(typed) = crate::types::extended::temporal_column_value(value, data_type) {
        return Value::Typed(typed);
    }
    if *data_type == DataType::Float {
        if let Some(value) = crate::types::float_input::from_json(value) {
            return Value::Float64(value);
        }
    }
    if let DataType::Vector(expected_dimensions) = data_type {
        if let Some(values) = value.as_array() {
            if (1..=16_000).contains(&values.len())
                && expected_dimensions.is_none_or(|dimensions| values.len() == dimensions)
            {
                let vector_values = values
                    .iter()
                    .map(|value| value.as_f64().and_then(parse_f64_to_f32))
                    .collect::<Option<Vec<_>>>();
                if let Some(vector_values) = vector_values {
                    return Value::Vector(Vector::new(vector_values));
                }
            }
        }
    }

    json_to_value(value)
}

fn parse_f64_to_f32(value: f64) -> Option<f32> {
    crate::vector::f64_to_finite_f32(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Cassie;
    use crate::types::{DataType, FieldSchema, Schema, Value};
    use uuid::Uuid;

    fn data_dir(label: &str) -> String {
        let mut dir = std::env::temp_dir();
        dir.push(format!("cassie-scan-{}-{}", label, Uuid::new_v4()));
        dir.to_string_lossy().to_string()
    }

    #[test]
    fn should_build_projected_rows_without_eager_lookup() {
        // Arrange
        let path = data_dir("projected-lazy-lookup");
        let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
        let collection = "scan_projected_lazy_lookup";
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "title".to_string(),
                data_type: DataType::Text,
                nullable: true,
            }],
        };
        cassie
            .midge
            .create_collection(collection, schema.clone())
            .expect("create collection");
        cassie.register_collection(collection, schema);
        cassie
            .midge
            .put_document(
                collection,
                Some("doc-1".to_string()),
                serde_json::json!({"title": "alpha"}),
            )
            .expect("put document");

        // Act
        let controls = QueryExecutionControls::from_limits(
            &cassie.runtime.limits(),
            std::time::Instant::now(),
        );
        let fields = ["title".to_string()];
        let batches = scan_projected_filtered(
            &cassie,
            None,
            &ProjectedFilteredScanRequest {
                collection,
                fields: &fields,
                limit: None,
                traversal: cassie_storage::adapter::RowTraversal::CompleteSource,
                document_filter: None,
                column_filter: None,
                controls: &controls,
            },
        )
        .expect("scan projected");

        // Assert
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), 1);
        assert!(!batches[0][0].lookup_initialized());
        // Entries are [_id, title]: `push_row_identity` always pushes the
        // reserved internal identity (`_id`) first, then the requested
        // `title` field.
        assert_eq!(
            batches[0][0].entries()[1].1,
            Value::String("alpha".to_string())
        );

        let _ = std::fs::remove_dir_all(path);
    }
}

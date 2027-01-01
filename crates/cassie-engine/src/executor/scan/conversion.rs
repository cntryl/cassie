use super::row_template::RowTemplate;
use super::{projected_document_matches, Cassie, CollectionSchema, ProjectedDocumentFilter};
use crate::executor::batch::{Batch, BatchRow};
use crate::executor::QueryError;
use crate::types::row_identity::is_identity_reference;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{AccountedDocument, DocumentRef};

pub(super) mod accounting;
mod proven;
pub(crate) use accounting::identifier_scratch_bytes;
pub(crate) use proven::own_proven_document;

pub(super) enum InputBatch {
    Accounted(Vec<AccountedDocument>),
    Owned(Vec<DocumentRef>),
}

impl InputBatch {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Accounted(documents) => documents.len(),
            Self::Owned(documents) => documents.len(),
        }
    }

    pub(super) fn accounted_bytes(&self) -> usize {
        match self {
            Self::Accounted(documents) => documents
                .iter()
                .map(AccountedDocument::accounted_bytes)
                .sum(),
            Self::Owned(_) => 0,
        }
    }

    fn document(&self, index: usize) -> &DocumentRef {
        match self {
            Self::Accounted(documents) => documents[index].document(),
            Self::Owned(documents) => &documents[index],
        }
    }
}

pub(super) struct Request<'a> {
    pub(super) rows: &'a RowTemplate,
    pub(super) filter: Option<&'a ProjectedDocumentFilter>,
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) parallel: bool,
    #[cfg(test)]
    pub(super) after_row: Option<&'a (dyn Fn() + Sync)>,
}

pub(super) struct ConvertedBatches {
    pub(super) batches: Vec<Batch>,
    pub(super) memory: QueryMemoryReservation,
}

/// Builds one row under its own reservation; `rows` stays charged to its owner.
pub(crate) fn own_document(
    document: &DocumentRef,
    rows: &RowTemplate,
    controls: &QueryExecutionControls,
) -> Result<(QueryMemoryReservation, BatchRow), QueryError> {
    own_payload(&document.id, &document.payload, rows, controls)
}

/// As [`own_document`], keeping the payload borrowed.
pub(crate) fn own_payload(
    id: &str,
    payload: &serde_json::Value,
    rows: &RowTemplate,
    controls: &QueryExecutionControls,
) -> Result<(QueryMemoryReservation, BatchRow), QueryError> {
    check_controls(controls)?;
    let memory = controls.reserve_query_memory(rows.row_bytes(id, payload)?)?;
    check_controls(controls)?;
    let row = super::hydrate_character_arrays(rows.row(id, payload), controls)?;
    check_controls(controls)?;
    Ok((memory, row))
}

pub(super) fn projected_value_heap(
    document: &DocumentRef,
    field: &str,
    schema: Option<&CollectionSchema>,
) -> Result<usize, CassieError> {
    if is_identity_reference(field, schema.is_some_and(CollectionSchema::declares_id)) {
        return Ok(document.id.len());
    }
    let value = document
        .payload
        .as_object()
        .and_then(|object| super::projected_field_value(object, field));
    value.map_or(Ok(0), |value| {
        accounting::value_heap(value, super::field_data_type(schema, field))
    })
}

pub(super) fn lookup_bytes(entries: usize, names_bytes: usize) -> Result<usize, CassieError> {
    accounting::add(
        accounting::hash_table_bytes::<(String, usize)>(entries)?,
        names_bytes,
    )
}

pub(super) fn check_controls(controls: &QueryExecutionControls) -> Result<(), QueryError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled.into());
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded.into());
    }
    Ok(())
}

/// Cancellation on every row, and the deadline when it is due.
pub(super) fn check_controls_at(
    controls: &QueryExecutionControls,
    row: usize,
) -> Result<(), QueryError> {
    if controls.is_canceled() || controls.deadline_due(row) {
        check_controls(controls)
    } else {
        Ok(())
    }
}

/// How the pages of one scan were converted, reported once for the scan.
#[derive(Default)]
pub(super) struct ConversionReport {
    workers: usize,
    batches: usize,
    rows: usize,
}

impl ConversionReport {
    pub(super) fn record(&self, cassie: &Cassie) {
        if self.workers < 2 {
            cassie.runtime.record_parallel_scan_fallback();
        } else {
            cassie
                .runtime
                .record_parallel_scan(self.workers, self.batches, self.rows);
        }
    }
}

pub(super) fn convert(
    cassie: &Cassie,
    inputs: Vec<InputBatch>,
    request: &Request<'_>,
    report: &mut ConversionReport,
) -> Result<ConvertedBatches, QueryError> {
    check_controls(request.controls)?;
    let worker_limit = worker_limit(cassie, request);
    let workers = worker_limit.min(inputs.len());
    let mut memory = request
        .controls
        .reserve_query_memory(accounting::conversion_bytes(&inputs, request, workers)?)?;
    check_controls(request.controls)?;
    let input_rows = inputs.iter().map(InputBatch::len).sum::<usize>();
    let guard = if workers < 2 {
        None
    } else {
        cassie.runtime.try_acquire_operator_workers(worker_limit)
    };
    let batches = if let Some(guard) = guard {
        let workers = guard.workers().min(inputs.len());
        let batches = convert_parallel(inputs, request, workers)?;
        report.workers = report.workers.max(workers);
        batches
    } else {
        convert_serial(inputs, request)?
    };
    check_controls(request.controls)?;
    let rows = batches.iter().map(Vec::len).sum::<usize>();
    report.batches += batches.len();
    report.rows += rows;
    if rows < input_rows {
        // Rows the filter rejected were admitted before they were compared.
        memory.shrink_to(accounting::converted_bytes(&batches)?.min(memory.bytes()));
    }
    Ok(ConvertedBatches { batches, memory })
}

pub(super) fn worker_limit(cassie: &Cassie, request: &Request<'_>) -> usize {
    if request.parallel {
        cassie.runtime.limits().parallel_scan_workers.max(1)
    } else {
        1
    }
}

fn convert_serial(
    inputs: Vec<InputBatch>,
    request: &Request<'_>,
) -> Result<Vec<Batch>, QueryError> {
    let mut output = Vec::with_capacity(inputs.len());
    for input in inputs {
        let batch = convert_batch(&input, request)?;
        if !batch.is_empty() {
            output.push(batch);
        }
    }
    Ok(output)
}

fn convert_batch(input: &InputBatch, request: &Request<'_>) -> Result<Batch, QueryError> {
    let mut rows = Vec::with_capacity(input.len());
    for index in 0..input.len() {
        check_controls_at(request.controls, index)?;
        let document = input.document(index);
        if request
            .filter
            .is_none_or(|filter| projected_document_matches(&document.payload, filter))
        {
            let row = request.rows.document_row(document);
            rows.push(super::hydrate_character_arrays(row, request.controls)?);
        }
        #[cfg(test)]
        if let Some(after_row) = request.after_row {
            after_row();
        }
    }
    check_controls(request.controls)?;
    Ok(rows)
}

fn convert_parallel(
    inputs: Vec<InputBatch>,
    request: &Request<'_>,
    workers: usize,
) -> Result<Vec<Batch>, QueryError> {
    let input_count = inputs.len();
    let mut partitions = Vec::with_capacity(workers);
    for worker in 0..workers {
        let count = input_count / workers + usize::from(worker < input_count % workers);
        partitions.push(Vec::with_capacity(count));
    }
    for (index, input) in inputs.into_iter().enumerate() {
        partitions[index % workers].push((index, input));
    }
    let mut indexed = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for partition in partitions {
            handles.push(scope.spawn(move || {
                let mut output = Vec::with_capacity(partition.len());
                for (index, input) in partition {
                    output.push((index, convert_batch(&input, request)?));
                }
                Ok::<_, QueryError>(output)
            }));
        }
        let mut joined = Vec::with_capacity(input_count);
        let mut failure = None;
        // Join every admitted worker before dropping the shared output reservation on error.
        for handle in handles {
            match super::super::worker::join_scoped_worker(handle, "parallel scan worker panicked")
            {
                Ok(Ok(output)) => joined.extend(output),
                Ok(Err(error)) | Err(error) => {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                }
            }
        }
        failure.map_or(Ok(joined), Err)
    })?;
    check_controls(request.controls)?;
    indexed.sort_unstable_by_key(|(index, _)| *index);
    let mut batches = Vec::with_capacity(input_count);
    for (_, batch) in indexed {
        if !batch.is_empty() {
            batches.push(batch);
        }
    }
    Ok(batches)
}

pub(super) fn convert_owned(
    cassie: &Cassie,
    documents: Vec<Vec<DocumentRef>>,
    request: &Request<'_>,
) -> Result<ConvertedBatches, QueryError> {
    let _input_memory = request.controls.reserve_query_memory(accounting::mul(
        documents.len(),
        std::mem::size_of::<InputBatch>(),
    )?)?;
    let shared = request
        .controls
        .reserve_query_memory(request.rows.shared_bytes()?)?;
    let inputs = documents.into_iter().map(InputBatch::Owned).collect();
    let mut report = ConversionReport::default();
    let mut converted = convert(cassie, inputs, request, &mut report)?;
    converted.memory.absorb(shared);
    report.record(cassie);
    Ok(converted)
}

#[cfg(test)]
mod tests;

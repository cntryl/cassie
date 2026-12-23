//! Reads a scan a page at a time, so the decoded documents of one page at most
//! coexist with the rows already converted.

use super::conversion::{
    check_controls, convert, worker_limit, ConversionReport, ConvertedBatches, InputBatch, Request,
};
use super::{controlled_storage_error, Cassie, SessionRowCursor};
use crate::executor::batch::{Batch, DEFAULT_BATCH_SIZE};
use crate::executor::QueryError;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::mul;
use std::mem::size_of;

/// Rows read before a scan knows how large its documents are.
const FIRST_PAGE_ROWS: usize = 64;
const MIN_PAGE_ROWS: usize = 16;
/// The part of the query budget that decoded documents aim to stay within.
const DOCUMENT_BUDGET_SHARE: usize = 8;

/// How many rows the next page of a scan reads.
pub(super) struct PageSize {
    rows: usize,
    workers: usize,
}

impl PageSize {
    pub(super) fn new(workers: usize) -> Self {
        Self {
            rows: FIRST_PAGE_ROWS,
            workers: workers.max(1),
        }
    }

    pub(super) fn rows(&self) -> usize {
        self.rows
    }

    /// Sizes later pages by the documents of this one.
    pub(super) fn observe(&mut self, page: &InputBatch, controls: &QueryExecutionControls) {
        let Some(average) = page.accounted_bytes().checked_div(page.len()) else {
            return;
        };
        let share = controls.query_memory_budget_bytes / DOCUMENT_BUDGET_SHARE / self.workers;
        self.rows = (share / average.max(1)).clamp(MIN_PAGE_ROWS, DEFAULT_BATCH_SIZE);
    }
}

/// Converts every row the cursor returns, up to `limit`.
pub(super) fn read_rows(
    cassie: &Cassie,
    mut cursor: SessionRowCursor,
    limit: Option<usize>,
    request: &Request<'_>,
) -> Result<ConvertedBatches, QueryError> {
    let controls = request.controls;
    let workers = worker_limit(cassie, request);
    let mut page_size = PageSize::new(workers);
    let mut remaining = limit.unwrap_or(usize::MAX);
    let mut memory = controls.reserve_query_memory(request.rows.shared_bytes()?)?;
    let mut batches = Vec::new();
    let mut report = ConversionReport::default();
    let mut exhausted = false;
    while !exhausted && remaining > 0 {
        check_controls(controls)?;
        let _slots = controls.reserve_query_memory(mul(workers, size_of::<InputBatch>())?)?;
        let mut pages = Vec::with_capacity(workers);
        while pages.len() < workers && remaining > 0 {
            let documents = cursor
                .next_accounted_documents(&cassie.midge, remaining.min(page_size.rows()), controls)
                .map_err(|error| controlled_storage_error(cassie, controls, error))?;
            if documents.is_empty() {
                exhausted = true;
                break;
            }
            remaining = remaining.saturating_sub(documents.len());
            let page = InputBatch::Accounted(documents);
            page_size.observe(&page, controls);
            pages.push(page);
        }
        if pages.is_empty() {
            break;
        }
        let converted = convert(cassie, pages, request, &mut report)?;
        memory.absorb(converted.memory);
        for rows in converted.batches {
            append_rows(&mut batches, rows);
        }
    }
    check_controls(controls)?;
    report.record(cassie);
    Ok(ConvertedBatches { batches, memory })
}

/// Fills the last batch before starting another, whatever size the pages had.
fn append_rows(batches: &mut Vec<Batch>, rows: Batch) {
    if rows.is_empty() {
        return;
    }
    match batches.last_mut() {
        Some(last) if last.len() + rows.len() <= DEFAULT_BATCH_SIZE => {
            last.reserve_exact(rows.len());
            last.extend(rows);
        }
        _ => batches.push(rows),
    }
}

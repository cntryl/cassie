//! The work one statement did, counted by the statement itself.
//!
//! Engine-wide totals stay in the runtime metrics. A statement also counts its
//! own storage and search work here, through its execution controls, so its
//! feedback describes that statement alone. Subtracting process-wide totals
//! would also charge it for whatever other sessions did meanwhile.
//!
//! Every clone and derivation of one statement's controls shares the same
//! counters, so work done by a parallel worker or a captured read is the
//! statement's work too.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{QueryExecutionControls, RuntimeState};

#[derive(Debug, Default)]
pub(crate) struct StatementWork {
    data_reads: AtomicU64,
    data_writes: AtomicU64,
    temp_writes: AtomicU64,
    candidates: AtomicU64,
    results: AtomicU64,
}

/// A reading of a statement's counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StatementWorkCounts {
    pub(crate) data_reads: u64,
    pub(crate) data_writes: u64,
    pub(crate) temp_writes: u64,
    pub(crate) candidates: u64,
    pub(crate) results: u64,
}

impl StatementWork {
    /// Counts one Data read or write, or one Temp write. Other families and
    /// Temp reads are not statement work that feedback describes.
    pub(crate) fn record_storage(&self, family: &str, write: bool) {
        let counter = if family.eq_ignore_ascii_case("data") {
            Some(if write {
                &self.data_writes
            } else {
                &self.data_reads
            })
        } else if family.eq_ignore_ascii_case("temp") && write {
            Some(&self.temp_writes)
        } else {
            None
        };
        if let Some(counter) = counter {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Counts the candidates and results of one search, vector or hybrid execution.
    pub(crate) fn record_search(&self, candidates: usize, results: usize) {
        self.candidates.fetch_add(
            u64::try_from(candidates).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.results.fetch_add(
            u64::try_from(results).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    pub(crate) fn counts(&self) -> StatementWorkCounts {
        StatementWorkCounts {
            data_reads: self.data_reads.load(Ordering::Relaxed),
            data_writes: self.data_writes.load(Ordering::Relaxed),
            temp_writes: self.temp_writes.load(Ordering::Relaxed),
            candidates: self.candidates.load(Ordering::Relaxed),
            results: self.results.load(Ordering::Relaxed),
        }
    }
}

impl StatementWorkCounts {
    /// The work done after `earlier` was read.
    pub(crate) fn since(self, earlier: Self) -> Self {
        Self {
            data_reads: self.data_reads.saturating_sub(earlier.data_reads),
            data_writes: self.data_writes.saturating_sub(earlier.data_writes),
            temp_writes: self.temp_writes.saturating_sub(earlier.temp_writes),
            candidates: self.candidates.saturating_sub(earlier.candidates),
            results: self.results.saturating_sub(earlier.results),
        }
    }
}

impl RuntimeState {
    /// Records a storage operation engine-wide and for the statement that made it.
    pub(crate) fn record_statement_storage_access(
        &self,
        controls: &QueryExecutionControls,
        family: &str,
        write: bool,
        success: bool,
    ) {
        self.record_storage_access(family, write, success);
        controls.statement_work().record_storage(family, write);
    }
}

#[cfg(test)]
#[path = "statement_work_tests.rs"]
mod tests;

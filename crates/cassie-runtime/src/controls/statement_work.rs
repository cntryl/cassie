//! Per-statement work counters shared by derived controls and worker clones.

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Default)]
pub struct StatementWork {
    data_reads: AtomicU64,
    data_writes: AtomicU64,
    temp_writes: AtomicU64,
    candidates: AtomicU64,
    results: AtomicU64,
}

/// A reading of a statement's counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementWorkCounts {
    pub data_reads: u64,
    pub data_writes: u64,
    pub temp_writes: u64,
    pub candidates: u64,
    pub results: u64,
}

impl StatementWork {
    /// Counts supported storage work; temp reads and other families are excluded.
    pub fn record_storage(&self, family: &str, write: bool) {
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

    /// Counts candidates and results of a search execution.
    pub fn record_search(&self, candidates: usize, results: usize) {
        self.candidates.fetch_add(
            u64::try_from(candidates).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.results.fetch_add(
            u64::try_from(results).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    #[must_use]
    pub fn counts(&self) -> StatementWorkCounts {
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
    /// Work done after `earlier` was read.
    #[must_use]
    pub fn since(self, earlier: Self) -> Self {
        Self {
            data_reads: self.data_reads.saturating_sub(earlier.data_reads),
            data_writes: self.data_writes.saturating_sub(earlier.data_writes),
            temp_writes: self.temp_writes.saturating_sub(earlier.temp_writes),
            candidates: self.candidates.saturating_sub(earlier.candidates),
            results: self.results.saturating_sub(earlier.results),
        }
    }
}

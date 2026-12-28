//! Per-statement work counters shared by derived controls and worker clones.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

mod read;
mod typed;
pub use read::{
    GroupedStarCounts, ObservedSourcePath, ObservedSourceRead, ObservedStorageMode, SourceReadKind,
    StatementReadCounts, TypedAggregateCounts,
};
pub use typed::{TypedDecline, TypedOperatorWork, TypedTransport};

#[derive(Debug, Default)]
pub struct StatementWork {
    data_reads: AtomicU64,
    data_writes: AtomicU64,
    temp_writes: AtomicU64,
    candidates: AtomicU64,
    results: AtomicU64,
    reads: OnceLock<read::StatementReads>,
    observe_phases: AtomicBool,
    phases: OnceLock<StatementPhases>,
    parse: OnceLock<Duration>,
}

/// Measured intervals within one admitted SELECT worker.
#[derive(Debug, Clone, Copy)]
pub struct StatementPhases {
    pub bind: Duration,
    pub plan: Duration,
    pub execution: Duration,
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
    /// Only slow-statement observation requests additional clock reads.
    pub fn observe_phases(&self) {
        self.observe_phases.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn observes_phases(&self) -> bool {
        self.observe_phases.load(Ordering::Relaxed)
    }

    /// Only a parse within this statement's admitted execution belongs here.
    pub fn record_parse(&self, elapsed: Duration) {
        if self.observes_phases() {
            let _ = self.parse.set(elapsed);
        }
    }

    #[must_use]
    pub fn parse_time(&self) -> Option<Duration> {
        self.parse.get().copied()
    }

    pub fn record_phases(&self, phases: StatementPhases) {
        if self.observes_phases() {
            let _ = self.phases.set(phases);
        }
    }

    #[must_use]
    pub fn phases(&self) -> Option<StatementPhases> {
        self.phases.get().copied()
    }

    /// Enables source observations for this operation and its derived controls.
    pub fn observe_source_reads(&self) {
        self.reads.get_or_init(read::StatementReads::default);
    }

    #[must_use]
    pub fn observes_source_reads(&self) -> bool {
        self.reads.get().is_some()
    }

    /// Accounts rows returned by an actual source cursor before SQL filtering.
    pub fn record_source_page(&self, path: SourceReadKind, rows: usize) {
        if let Some(reads) = self.reads.get() {
            reads.record_page(path, rows);
        }
    }

    #[must_use]
    pub fn read_counts(&self) -> StatementReadCounts {
        self.reads
            .get()
            .map_or_default(read::StatementReads::counts)
    }

    pub fn record_typed_transport(&self, transport: TypedTransport) {
        if let Some(reads) = self.reads.get() {
            reads.typed.record_transport(transport);
        }
    }

    pub fn record_typed_filter(&self, input: usize, selected: usize) {
        if let Some(reads) = self.reads.get() {
            reads.typed.record_filter(input, selected);
        }
    }

    pub fn record_typed_output(&self, rows: usize) {
        if let Some(reads) = self.reads.get() {
            reads.typed.record_output(rows);
        }
    }

    pub fn record_typed_decline_reason(&self, reason: TypedDecline) {
        if let Some(reads) = self.reads.get() {
            reads.typed.record_decline(reason);
        }
    }

    pub fn record_typed_aggregate_attempt(&self) {
        if let Some(reads) = self.reads.get() {
            reads
                .typed_aggregate
                .attempts
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_typed_aggregate_decline(&self) {
        if let Some(reads) = self.reads.get() {
            reads
                .typed_aggregate
                .declines
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_typed_aggregate_completion(&self) {
        if let Some(reads) = self.reads.get() {
            reads
                .typed_aggregate
                .completions
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_typed_grouped_aggregate_attempt(&self) {
        if let Some(reads) = self.reads.get() {
            reads
                .typed_grouped_aggregate
                .attempts
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_typed_grouped_aggregate_decline(&self) {
        if let Some(reads) = self.reads.get() {
            reads
                .typed_grouped_aggregate
                .declines
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_typed_grouped_aggregate_completion(&self) {
        if let Some(reads) = self.reads.get() {
            reads
                .typed_grouped_aggregate
                .completions
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Records one completed typed grouping without including output or container memory.
    pub fn record_grouped_star(&self, rows: usize, groups: usize, bytes: usize) {
        if let Some(reads) = self.reads.get() {
            reads.record_grouped_star(rows, groups, bytes);
        }
    }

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

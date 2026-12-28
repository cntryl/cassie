//! Fixed-size observations of the SQL source readers.

use super::typed::{Snapshot, TypedOperatorWork, TypedOperators};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Debug, Clone, Copy)]
pub enum SourceReadKind {
    HeapScan,
    NamedHeap,
    ColumnScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedSourcePath {
    CollectionScan,
    IndexCandidates,
    Mixed,
}

impl ObservedSourcePath {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CollectionScan => "collection_scan",
            Self::IndexCandidates => "index_candidates",
            Self::Mixed => "mixed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedStorageMode {
    Row,
    Column,
    Mixed,
}

impl ObservedStorageMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Column => "column",
            Self::Mixed => "mixed",
        }
    }
}

/// Successful reads at covered cursor boundaries, including an empty page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct ObservedSourceRead {
    pub path: ObservedSourcePath,
    pub rows: u64,
    pub storage_mode: ObservedStorageMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct TypedAggregateCounts {
    pub attempts: u64,
    pub declines: u64,
    pub completions: u64,
}

impl TypedAggregateCounts {
    fn since(self, earlier: Self) -> Self {
        Self {
            attempts: self.attempts.saturating_sub(earlier.attempts),
            declines: self.declines.saturating_sub(earlier.declines),
            completions: self.completions.saturating_sub(earlier.completions),
        }
    }
}

/// Work in successful grouped star folds, before output filtering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct GroupedStarCounts {
    pub completed: u64,
    pub joined_rows: u64,
    pub groups: u64,
    pub group_payload_bytes: u64,
}

impl GroupedStarCounts {
    fn since(self, earlier: Self) -> Self {
        Self {
            completed: self.completed.saturating_sub(earlier.completed),
            joined_rows: self.joined_rows.saturating_sub(earlier.joined_rows),
            groups: self.groups.saturating_sub(earlier.groups),
            group_payload_bytes: self
                .group_payload_bytes
                .saturating_sub(earlier.group_payload_bytes),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementReadCounts {
    heap: PageCounts,
    named: PageCounts,
    column: PageCounts,
    pub typed_aggregate: TypedAggregateCounts,
    pub typed_grouped_aggregate: TypedAggregateCounts,
    pub grouped_star: GroupedStarCounts,
    typed: Snapshot,
}

impl StatementReadCounts {
    #[must_use]
    pub fn since(self, earlier: Self) -> Self {
        Self {
            grouped_star: self.grouped_star.since(earlier.grouped_star),
            typed: self.typed.since(earlier.typed),
            heap: self.heap.since(earlier.heap),
            named: self.named.since(earlier.named),
            column: self.column.since(earlier.column),
            typed_aggregate: self.typed_aggregate.since(earlier.typed_aggregate),
            typed_grouped_aggregate: self
                .typed_grouped_aggregate
                .since(earlier.typed_grouped_aggregate),
        }
    }

    #[must_use]
    pub fn typed_work(self) -> Option<TypedOperatorWork> {
        (self.typed.work.batches > 0
            || self.typed_aggregate.completions > 0
            || self.typed_grouped_aggregate.completions > 0)
            .then_some(self.typed.work)
    }

    #[must_use]
    pub fn typed_decline_reason(self) -> Option<&'static str> {
        self.typed.reason()
    }

    #[must_use]
    pub fn source(self) -> Option<ObservedSourceRead> {
        let heap = self.heap.pages != 0;
        let named = self.named.pages != 0;
        let column = self.column.pages != 0;
        let path = match (heap || column, named) {
            (false, false) => return None,
            (true, false) => ObservedSourcePath::CollectionScan,
            (false, true) => ObservedSourcePath::IndexCandidates,
            (true, true) => ObservedSourcePath::Mixed,
        };
        let storage_mode = match (heap || named, column) {
            (true, true) => ObservedStorageMode::Mixed,
            (false, true) => ObservedStorageMode::Column,
            (_, false) => ObservedStorageMode::Row,
        };
        Some(ObservedSourceRead {
            path,
            rows: self
                .heap
                .rows
                .saturating_add(self.named.rows)
                .saturating_add(self.column.rows),
            storage_mode,
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct StatementReads {
    heap: PageWork,
    named: PageWork,
    column: PageWork,
    pub(super) typed: TypedOperators,
    pub(super) typed_aggregate: AggregateWork,
    pub(super) typed_grouped_aggregate: AggregateWork,
    star_completions: AtomicU64,
    star_rows: AtomicU64,
    star_groups: AtomicU64,
    star_payload_bytes: AtomicU64,
}

impl StatementReads {
    pub(super) fn record_page(&self, path: SourceReadKind, rows: usize) {
        let counts = match path {
            SourceReadKind::HeapScan => &self.heap,
            SourceReadKind::NamedHeap => &self.named,
            SourceReadKind::ColumnScan => &self.column,
        };
        counts
            .rows
            .fetch_add(u64::try_from(rows).unwrap_or(u64::MAX), Relaxed);
        counts.pages.fetch_add(1, Relaxed);
    }

    pub(super) fn record_grouped_star(&self, rows: usize, groups: usize, bytes: usize) {
        self.star_rows.fetch_add(rows as u64, Relaxed);
        self.star_groups.fetch_add(groups as u64, Relaxed);
        self.star_payload_bytes.fetch_add(bytes as u64, Relaxed);
        self.star_completions.fetch_add(1, Relaxed);
    }

    pub(super) fn counts(&self) -> StatementReadCounts {
        StatementReadCounts {
            grouped_star: GroupedStarCounts {
                completed: self.star_completions.load(Relaxed),
                joined_rows: self.star_rows.load(Relaxed),
                groups: self.star_groups.load(Relaxed),
                group_payload_bytes: self.star_payload_bytes.load(Relaxed),
            },
            typed: self.typed.counts(),
            heap: self.heap.counts(),
            named: self.named.counts(),
            column: self.column.counts(),
            typed_aggregate: self.typed_aggregate.counts(),
            typed_grouped_aggregate: self.typed_grouped_aggregate.counts(),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct AggregateWork {
    pub(super) attempts: AtomicU64,
    pub(super) declines: AtomicU64,
    pub(super) completions: AtomicU64,
}

impl AggregateWork {
    fn counts(&self) -> TypedAggregateCounts {
        TypedAggregateCounts {
            attempts: self.attempts.load(Relaxed),
            declines: self.declines.load(Relaxed),
            completions: self.completions.load(Relaxed),
        }
    }
}

#[derive(Debug, Default)]
struct PageWork {
    rows: AtomicU64,
    pages: AtomicU64,
}

impl PageWork {
    fn counts(&self) -> PageCounts {
        PageCounts {
            pages: self.pages.load(Relaxed),
            rows: self.rows.load(Relaxed),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PageCounts {
    rows: u64,
    pages: u64,
}

impl PageCounts {
    fn since(self, earlier: Self) -> Self {
        Self {
            rows: self.rows.saturating_sub(earlier.rows),
            pages: self.pages.saturating_sub(earlier.pages),
        }
    }
}

//! Fixed-size observations of the SQL source readers.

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementReadCounts {
    heap: PageCounts,
    named: PageCounts,
    column: PageCounts,
    pub typed_aggregate: TypedAggregateCounts,
}

impl StatementReadCounts {
    #[must_use]
    pub fn since(self, earlier: Self) -> Self {
        let typed = self.typed_aggregate;
        let earlier_typed = earlier.typed_aggregate;
        Self {
            heap: self.heap.since(earlier.heap),
            named: self.named.since(earlier.named),
            column: self.column.since(earlier.column),
            typed_aggregate: TypedAggregateCounts {
                attempts: typed.attempts.saturating_sub(earlier_typed.attempts),
                declines: typed.declines.saturating_sub(earlier_typed.declines),
                completions: typed.completions.saturating_sub(earlier_typed.completions),
            },
        }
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
    pub(super) typed_attempts: AtomicU64,
    pub(super) typed_declines: AtomicU64,
    pub(super) typed_completions: AtomicU64,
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

    pub(super) fn counts(&self) -> StatementReadCounts {
        StatementReadCounts {
            heap: self.heap.counts(),
            named: self.named.counts(),
            column: self.column.counts(),
            typed_aggregate: TypedAggregateCounts {
                attempts: self.typed_attempts.load(Relaxed),
                declines: self.typed_declines.load(Relaxed),
                completions: self.typed_completions.load(Relaxed),
            },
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

//! Measured operator boundaries, kept separate from planner estimates.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Debug, Clone, Copy)]
pub enum TypedTransport {
    HeapLane,
    Document,
    Column,
    Encoded,
    Replay,
}

#[derive(Debug, Clone, Copy)]
pub enum TypedDecline {
    MemoryFloor,
    UnsupportedSource,
    UnsupportedProjection,
    UnsupportedPredicate,
    UnsupportedDistinct,
    UnavailableTransport,
}

const REASONS: [(&str, TypedDecline); 6] = [
    ("memory_floor", TypedDecline::MemoryFloor),
    ("unsupported_source", TypedDecline::UnsupportedSource),
    (
        "unsupported_projection",
        TypedDecline::UnsupportedProjection,
    ),
    ("unsupported_predicate", TypedDecline::UnsupportedPredicate),
    ("unsupported_distinct", TypedDecline::UnsupportedDistinct),
    ("unavailable_transport", TypedDecline::UnavailableTransport),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct TypedOperatorWork {
    pub batches: u64,
    pub input_rows: u64,
    pub selected_rows: u64,
    pub output_rows: u64,
    pub heap_lane_batches: u64,
    pub document_batches: u64,
    pub column_batches: u64,
    pub encoded_batches: u64,
    pub replay_batches: u64,
}

#[derive(Debug, Default)]
pub(super) struct TypedOperators {
    batches: AtomicU64,
    input_rows: AtomicU64,
    selected_rows: AtomicU64,
    output_rows: AtomicU64,
    heap_lane_batches: AtomicU64,
    document_batches: AtomicU64,
    column_batches: AtomicU64,
    encoded_batches: AtomicU64,
    replay_batches: AtomicU64,
    declines: [AtomicU64; REASONS.len()],
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) work: TypedOperatorWork,
    declines: [u64; REASONS.len()],
}

impl Snapshot {
    pub(super) fn since(self, earlier: Self) -> Self {
        let now = self.work;
        let then = earlier.work;
        Self {
            work: TypedOperatorWork {
                batches: now.batches.saturating_sub(then.batches),
                input_rows: now.input_rows.saturating_sub(then.input_rows),
                selected_rows: now.selected_rows.saturating_sub(then.selected_rows),
                output_rows: now.output_rows.saturating_sub(then.output_rows),
                heap_lane_batches: now.heap_lane_batches.saturating_sub(then.heap_lane_batches),
                document_batches: now.document_batches.saturating_sub(then.document_batches),
                column_batches: now.column_batches.saturating_sub(then.column_batches),
                encoded_batches: now.encoded_batches.saturating_sub(then.encoded_batches),
                replay_batches: now.replay_batches.saturating_sub(then.replay_batches),
            },
            declines: std::array::from_fn(|index| {
                self.declines[index].saturating_sub(earlier.declines[index])
            }),
        }
    }

    pub(super) fn reason(self) -> Option<&'static str> {
        let mut reasons = REASONS
            .into_iter()
            .filter(|(_, reason)| self.declines[*reason as usize] != 0);
        let (first, _) = reasons.next()?;
        Some(if reasons.next().is_some() {
            "mixed"
        } else {
            first
        })
    }
}

impl TypedOperators {
    pub(super) fn record_transport(&self, kind: TypedTransport) {
        let counter = match kind {
            TypedTransport::HeapLane => &self.heap_lane_batches,
            TypedTransport::Document => &self.document_batches,
            TypedTransport::Column => &self.column_batches,
            TypedTransport::Encoded => &self.encoded_batches,
            TypedTransport::Replay => &self.replay_batches,
        };
        counter.fetch_add(1, Relaxed);
    }

    pub(super) fn record_filter(&self, input: usize, selected: usize) {
        self.batches.fetch_add(1, Relaxed);
        self.input_rows.fetch_add(input as u64, Relaxed);
        self.selected_rows.fetch_add(selected as u64, Relaxed);
    }

    pub(super) fn record_output(&self, rows: usize) {
        self.output_rows.fetch_add(rows as u64, Relaxed);
    }

    pub(super) fn record_decline(&self, reason: TypedDecline) {
        self.declines[reason as usize].fetch_add(1, Relaxed);
    }

    pub(super) fn counts(&self) -> Snapshot {
        Snapshot {
            work: TypedOperatorWork {
                batches: self.batches.load(Relaxed),
                input_rows: self.input_rows.load(Relaxed),
                selected_rows: self.selected_rows.load(Relaxed),
                output_rows: self.output_rows.load(Relaxed),
                heap_lane_batches: self.heap_lane_batches.load(Relaxed),
                document_batches: self.document_batches.load(Relaxed),
                column_batches: self.column_batches.load(Relaxed),
                encoded_batches: self.encoded_batches.load(Relaxed),
                replay_batches: self.replay_batches.load(Relaxed),
            },
            declines: std::array::from_fn(|index| self.declines[index].load(Relaxed)),
        }
    }
}

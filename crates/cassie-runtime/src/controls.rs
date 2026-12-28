//! Request execution controls shared by every subsystem: deadlines,
//! cancellation, memory admission, statement counters and test boundaries.

mod execution;
mod execution_control;
mod lane_checks;
mod partial_explain;
pub mod scan_control;
mod settings;
mod statement_read;
mod statement_work;
pub mod test_pause;

pub use execution::{
    memory_budget_error, QueryCancellationHandle, QueryExecutionControls, QueryMemoryReservation,
};
pub use settings::{ExecutionSettings, DEFAULT_BATCH_SIZE};
pub use statement_read::StatementReadOwner;
pub use statement_work::{
    GroupedStarCounts, ObservedSourcePath, ObservedSourceRead, ObservedStorageMode, SourceReadKind,
    StatementPhases, StatementReadCounts, StatementWork, StatementWorkCounts, TypedAggregateCounts,
    TypedDecline, TypedOperatorWork, TypedTransport,
};

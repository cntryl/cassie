use cassie_runtime::QueryResult;
use std::time::Duration;

#[cfg(test)]
#[path = "result_ownership_tests.rs"]
mod result_ownership_tests;

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct ExecutionBreakdownMicros {
    pub scan_us: u64,
    pub row_decode_us: u64,
    pub filter_us: u64,
    pub projection_us: u64,
    pub sort_us: u64,
    pub result_build_us: u64,
    pub stats_us: u64,
}

#[derive(Debug, Clone)]
pub struct ExecutionBreakdownOutput {
    pub result: QueryResult,
    pub breakdown: ExecutionBreakdownMicros,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ExecutionBreakdownDurations {
    pub(crate) scan: Duration,
    pub(crate) row_decode: Duration,
    pub(crate) filter: Duration,
    pub(crate) projection: Duration,
    pub(crate) sort: Duration,
    pub(crate) result_build: Duration,
    pub(crate) stats: Duration,
}

impl ExecutionBreakdownDurations {
    pub(crate) fn into_micros(self) -> ExecutionBreakdownMicros {
        ExecutionBreakdownMicros {
            scan_us: duration_micros(self.scan),
            row_decode_us: duration_micros(self.row_decode),
            filter_us: duration_micros(self.filter),
            projection_us: duration_micros(self.projection),
            sort_us: duration_micros(self.sort),
            result_build_us: duration_micros(self.result_build),
            stats_us: duration_micros(self.stats),
        }
    }
}

fn duration_micros(duration: Duration) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    duration.as_micros().try_into().unwrap_or(u64::MAX).max(1)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::duration_micros;

    #[test]
    fn should_report_sub_microsecond_execution_stages_as_one_microsecond() {
        // Arrange
        let measured = Duration::from_nanos(1);

        // Act
        let micros = duration_micros(measured);

        // Assert
        assert_eq!(micros, 1);
        assert_eq!(duration_micros(Duration::ZERO), 0);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("value out of range: overflow")]
    FloatPowerOverflow,

    #[error("value out of range: underflow")]
    FloatPowerUnderflow,

    #[error("{0}")]
    General(String),

    #[error("query memory budget exceeded: {} > {}", .0.requested, .0.budget)]
    SortRunWorkspaceRefused(cassie_core::request::MemoryBudgetError),

    #[error(transparent)]
    Cassie(#[from] cassie_runtime::CassieError),
}

impl From<cassie_storage::StorageError> for QueryError {
    fn from(error: cassie_storage::StorageError) -> Self {
        Self::Cassie(error.into())
    }
}

impl From<cassie_runtime::result::ResultRenderError> for QueryError {
    fn from(error: cassie_runtime::result::ResultRenderError) -> Self {
        Self::Cassie(error.into())
    }
}

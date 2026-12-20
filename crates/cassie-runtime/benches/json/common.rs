use std::time::Instant;

use cassie_bench_support::stress::StressCase;
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

pub(super) fn settings(limit: Option<usize>) -> ExecutionSettings {
    let default = ExecutionSettings::default();
    ExecutionSettings {
        query_memory_budget_bytes: limit.unwrap_or(default.query_memory_budget_bytes),
        query_timeout_ms: 0,
        ..default
    }
}

pub(super) fn controls(limit: Option<usize>) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(settings(limit), Instant::now())
}

pub(super) fn setup_time(case: StressCase, start: Instant) -> StressCase {
    case.metadata(
        "setup_time_ns",
        start.elapsed().as_nanos().max(1).to_string(),
    )
}

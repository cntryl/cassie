//! Structured scalar kernels, checked against independent expected results.

use cassie_bench_support::stress::CassieStressRunner;
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};
use std::time::Instant;

#[path = "structured/arrays.rs"]
mod arrays;
#[path = "structured/json.rs"]
mod json;
#[path = "structured/oracles.rs"]
mod oracles;
#[path = "structured/semantic.rs"]
mod semantic;
#[path = "structured/temporal.rs"]
mod temporal;

pub(crate) fn run(runner: &mut CassieStressRunner) {
    json::run(runner);
    arrays::run(runner);
    temporal::run(runner);
    semantic::run(runner);
}

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 0,
            query_memory_budget_bytes: budget,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

const BUDGET: usize = 1_048_576;

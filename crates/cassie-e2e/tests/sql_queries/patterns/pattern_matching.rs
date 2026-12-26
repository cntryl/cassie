//! PostgreSQL 18 pattern and regular-expression behavior tracked by #799.

use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::CassieError;

use crate::support_sql_fixture::{sql_fixture, sql_fixture_with_config, SqlFixture};

fn current_accounted_memory_bytes(fixture: &SqlFixture) -> u64 {
    fixture.cassie.metrics()["query"]["current_accounted_memory_bytes"]
        .as_u64()
        .expect("current accounted query memory")
}

#[path = "pattern_matching/semantics.rs"]
mod pattern_matching_semantics;

#[path = "pattern_matching/nulls.rs"]
mod pattern_matching_nulls;

#[path = "pattern_matching/parameters.rs"]
mod pattern_matching_parameters;

#[path = "pattern_matching/cancellation.rs"]
mod cancellation;

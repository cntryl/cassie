//! Focused PostgreSQL 18 aggregate edge cases beyond the broader owner suites.

use cassie::types::Value;

use super::super::support_sql_fixture::sql_fixture;

#[path = "ordered_set/hypothetical_multicolumn.rs"]
mod hypothetical_multicolumn;

fn assert_float_near(value: &Value, expected: f64) {
    let Value::Float64(actual) = value else {
        panic!("expected a float value, got {value:?}");
    };
    assert!(
        (*actual - expected).abs() < 1e-12,
        "expected {expected:?}, got {actual:?}"
    );
}

#[path = "boolean/aggregate_semantic_edges.rs"]
mod aggregate_semantic_edges;

#[path = "statistical/aggregate_semantic_edges.rs"]
mod statistical_aggregate_semantic_edges;

#[path = "ordered_set/aggregate_semantic_edges.rs"]
mod ordered_set_aggregate_semantic_edges;

#[path = "bit_bytea/aggregate_semantic_edges.rs"]
mod bit_bytea_aggregate_semantic_edges;

#[path = "windows/aggregate_semantic_edges.rs"]
mod windows_aggregate_semantic_edges;

#[path = "arrays/aggregate_semantic_edges.rs"]
mod arrays_aggregate_semantic_edges;

#[path = "json/aggregate_semantic_edges.rs"]
mod json_aggregate_semantic_edges;

//! SQL argument shapes and FILTER semantics independent of expression reuse.

use super::{try_execute, Cassie, CassieSession, QueryExecutionControls, Value};
use std::time::Instant;

fn fixture() -> (Cassie, CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE expression_inputs (n BIGINT, picked BOOLEAN)",
        "INSERT INTO expression_inputs VALUES (2, TRUE), (0, FALSE), (NULL, NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

fn typed(
    cassie: &Cassie,
    session: &CassieSession,
    controls: &QueryExecutionControls,
    sql: &str,
) -> Option<Vec<Vec<Value>>> {
    let statement = crate::sql::parse_statement(sql).expect("statement");
    let plan =
        super::super::super::build_logical_plan_in_session(cassie, Some(session), &statement)
            .expect("plan");
    try_execute(
        cassie,
        Some(session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        controls,
    )
    .expect("controlled execution")
    .map(|rows| {
        rows.iter()
            .map(|row| {
                row.entries()
                    .iter()
                    .map(|(_, value)| value.clone())
                    .collect()
            })
            .collect()
    })
}

#[test]
fn should_preserve_distinct_filter_masks_for_identical_case_arguments() {
    // Arrange
    let (cassie, session) = fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let sql = "SELECT SUM(CASE WHEN n = 2 THEN 3 WHEN n = 0 THEN 1 ELSE NULL END) \
        FILTER (WHERE picked), \
        SUM(CASE WHEN n = 2 THEN 3 WHEN n = 0 THEN 1 ELSE NULL END) \
        FILTER (WHERE NOT picked) FROM expression_inputs";

    // Act
    let result = typed(&cassie, &session, &controls, sql).expect("typed CASE");

    // Assert
    assert_eq!(result, [vec![Value::Int64(3), Value::Int64(1)]]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_each_case_input_in_typed_sql_aggregates() {
    // Arrange
    let (cassie, session) = fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let sql = "SELECT SUM(CASE WHEN n = 2 THEN 3 ELSE 0 END), \
        COUNT(CASE WHEN n = 2 THEN 3 ELSE 0 END), \
        SUM(CASE WHEN n = 2 THEN 4 ELSE 0 END) FROM expression_inputs";

    // Act
    let result = typed(&cassie, &session, &controls, sql).expect("typed CASE");

    // Assert
    assert_eq!(
        result,
        [vec![Value::Int64(3), Value::Int64(3), Value::Int64(4)]]
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
/// Refs #1864
fn should_evaluate_an_admitted_integer_case_once_for_sum_and_count() {
    // Arrange
    let (cassie, session) = fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let sql = "SELECT SUM(CASE WHEN picked THEN n ELSE 0 END), \
        COUNT(CASE WHEN picked THEN n ELSE 0 END) FROM expression_inputs";
    crate::executor::typed_batch::input_work::take();

    // Act
    let result = typed(&cassie, &session, &controls, sql).expect("typed CASE");
    let work = crate::executor::typed_batch::input_work::take();

    // Assert
    assert_eq!(result, [vec![Value::Int64(2), Value::Int64(3)]]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(work.cases, 3);
}

#[test]
fn should_keep_unsupported_arithmetic_aggregate_arguments_on_sql_fallback() {
    // Arrange
    let (cassie, session) = fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let sql = "SELECT SUM(n + 1) FROM expression_inputs";

    // Act
    let declined = typed(&cassie, &session, &controls, sql);
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("SQL fallback");

    // Assert
    assert!(declined.is_none());
    assert_eq!(result.rows(), &[vec![Value::Int64(4)]]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

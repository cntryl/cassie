//! Shared aggregate expressions preserve filtered demand and scalar results.
use super::*;
use std::time::Instant;

fn fixture() -> (Cassie, CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE expression_rows (kind TEXT, denom BIGINT, n BIGINT)",
        "INSERT INTO expression_rows VALUES \
            ('credit', 2, 2), ('debit', 0, NULL), ('credit', NULL, NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture SQL");
    }
    (cassie, session)
}

fn typed(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<Vec<Value>, String> {
    let statement = crate::sql::parse_statement(sql).expect("statement");
    let plan = super::super::super::build_logical_plan_in_session(
        cassie,
        Some(session),
        &statement,
    )
    .expect("plan");
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    let output = try_execute(cassie, Some(session), &plan, &[], &controls)
        .map(|output| {
            output
                .expect("selected typed aggregate path")
                .into_iter()
                .next()
                .expect("aggregate row")
                .entries()
                .iter()
                .map(|(_, value)| value.clone())
                .collect()
        })
        .map_err(|error| error.to_string());
    assert_eq!(controls.current_query_memory_bytes(), 0);
    output
}

#[test]
fn should_reuse_shared_and_evaluate_unshared_aggregate_subexpressions() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(n + 1), AVG(n + 1), SUM(n + 2) FROM expression_rows",
    )
    .expect("typed aggregates");

    // Assert
    assert_eq!(values[0], Value::Int64(3));
    assert_eq!(values[1], Value::String("3.00000000000000000000".to_owned()));
    assert_eq!(values[2], Value::Int64(4));
}

#[test]
fn should_key_shared_expression_lanes_by_source_position_across_filter_masks() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(denom + 1) FILTER (WHERE kind = 'credit'), \
            SUM(denom + 1) FILTER (WHERE kind = 'debit') FROM expression_rows",
    )
    .expect("each aggregate must use its own source rows");

    // Assert
    assert_eq!(values, [Value::Int64(3), Value::Int64(1)]);
}

#[test]
fn should_not_evaluate_a_zero_divisor_excluded_by_aggregate_filter() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(10 / denom) FILTER (WHERE kind = 'credit') FROM expression_rows",
    )
    .expect("excluded debit row must remain undemanded");

    // Assert
    assert_eq!(values, [Value::Int64(5)]);
}

#[test]
fn should_preserve_case_short_circuiting_for_shared_erroring_aggregate_expressions() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(CASE WHEN denom <> 0 THEN 10 / denom ELSE NULL END), \
            COUNT(CASE WHEN denom <> 0 THEN 10 / denom ELSE NULL END) \
            FROM expression_rows",
    )
    .expect("CASE must skip the zero divisor and return NULL for NULL input");

    // Assert
    assert_eq!(values, [Value::Int64(5), Value::Int64(1)]);
}

#[test]
fn should_preserve_and_or_short_circuiting_for_shared_aggregate_subexpressions() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT COUNT(CASE WHEN denom = 0 OR 10 / denom > 1 THEN 1 END), \
            SUM(CASE WHEN denom = 0 OR 10 / denom > 1 THEN 1 ELSE 0 END) \
            FROM expression_rows",
    )
    .expect("OR must skip division for the zero divisor");

    // Assert
    assert_eq!(values, [Value::Int64(2), Value::Int64(2)]);
}

#[test]
fn should_preserve_null_and_overflow_results_for_shared_aggregate_expressions() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE expression_edges (n BIGINT)",
        "INSERT INTO expression_edges VALUES (2), (NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture SQL");
    }

    // Act
    let nulls = typed(
        &cassie,
        &session,
        "SELECT SUM(n + 1), COUNT(n + 1) FROM expression_edges",
    )
    .expect("NULL inputs must remain NULL");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO expression_edges VALUES (9223372036854775807)",
            vec![],
        )
        .expect("overflow row");
    let overflow = typed(
        &cassie,
        &session,
        "SELECT SUM(n + 1), AVG(n + 1) FROM expression_edges",
    );

    // Assert
    assert_eq!(nulls, [Value::Int64(3), Value::Int64(1)]);
    assert!(overflow.is_err());
}

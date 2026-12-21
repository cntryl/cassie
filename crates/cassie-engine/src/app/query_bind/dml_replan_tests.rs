//! A prepared DML statement whose target changed after Describe but is still
//! valid at Bind replans there, as PostgreSQL does, instead of failing.
use super::*;
use crate::types::Value;
use std::time::Instant;

fn cassie() -> Cassie {
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("Cassie");
    cassie.startup().expect("startup");
    cassie
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, Vec::new())
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn count(cassie: &Cassie, session: &CassieSession, relation: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(
            session,
            &format!("SELECT COUNT(*) FROM {relation}"),
            Vec::new(),
        )
        .expect("count rows")
        .rows()
        .to_vec()
}

/// Describes `sql` in the session's current scope and returns its Bind inputs.
fn describe(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
) -> (ParsedStatement, u64, cassie_runtime::cache::PlanCacheKey) {
    let parsed = crate::sql::parse_statement(sql).expect("parse prepared DML");
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    cassie
        .describe_pgwire_parsed_statement_for_session(session, parsed.clone(), fingerprint, &[20])
        .expect("describe prepared DML");
    let key = cassie
        .prepared_dml_plan_cache_key_for_session(session, &parsed, fingerprint, &[20])
        .expect("Describe-time DML key");
    (parsed, fingerprint, key)
}

#[test]
fn should_replan_prepared_dml_after_search_path_moves_to_a_valid_target() {
    // Arrange
    let cassie = cassie();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE SCHEMA replan_a",
        "CREATE SCHEMA replan_b",
        "CREATE TABLE replan_a.replan_probe (v BIGINT)",
        "CREATE TABLE replan_b.replan_probe (v BIGINT)",
    ] {
        run(&cassie, &session, sql);
    }
    session.set_search_path(vec!["replan_a".to_owned()]);
    let (parsed, fingerprint, describe_key) = describe(
        &cassie,
        &session,
        "INSERT INTO replan_probe (v) VALUES ($1)",
    );
    let controls = cassie.runtime.query_controls(Instant::now());

    // Act
    session.set_search_path(vec!["replan_b".to_owned()]);
    let bound = cassie.validate_pgwire_bind_with_controls_and_describe_key(
        &session,
        parsed,
        fingerprint,
        &[20],
        &[Value::Int64(21)],
        (&controls, Some(&describe_key)),
    );

    // Assert
    assert!(bound.is_ok(), "valid scope_b target must bind: {bound:?}");
}

#[test]
fn should_replan_prepared_dml_after_same_shape_target_replacement() {
    // Arrange
    let cassie = cassie();
    let session = cassie.create_session("tester", None);
    run(
        &cassie,
        &session,
        "CREATE TABLE replan_same_shape (v BIGINT)",
    );
    let (parsed, fingerprint, describe_key) = describe(
        &cassie,
        &session,
        "INSERT INTO replan_same_shape (v) VALUES ($1)",
    );
    let controls = cassie.runtime.query_controls(Instant::now());

    // Act
    run(&cassie, &session, "DROP TABLE replan_same_shape");
    run(
        &cassie,
        &session,
        "CREATE TABLE replan_same_shape (v BIGINT)",
    );
    let bound = cassie.validate_pgwire_bind_with_controls_and_describe_key(
        &session,
        parsed,
        fingerprint,
        &[20],
        &[Value::Int64(7)],
        (&controls, Some(&describe_key)),
    );

    // Assert
    assert!(bound.is_ok(), "same-shape replacement must bind: {bound:?}");
    assert_eq!(
        count(&cassie, &session, "replan_same_shape"),
        vec![vec![Value::Int64(0)]]
    );
}

//! A clean parameterless admission is reused only in the same statement,
//! user, database, search path and catalog revision, and never changes an outcome.

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie_runtime::CassieError;

const READ: &str = "SELECT title FROM admission_rows WHERE flag = 'maybe'";

fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    // Every read must execute, never replay a cached result.
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<(), CassieError> {
    cassie.execute_sql(session, sql, vec![]).map(|_| ())
}

fn reuses(cassie: &Cassie) -> u64 {
    cassie.metrics()["runtime"]["parameter_admission_reuses"]
        .as_u64()
        .expect("admission reuse counter")
}

#[test]
fn should_reuse_a_clean_parameterless_admission() {
    // Arrange
    let (cassie, session) = fixture();
    assert!(run(
        &cassie,
        &session,
        "CREATE TABLE admission_rows (title TEXT, flag TEXT)"
    )
    .is_ok());
    let before = reuses(&cassie);

    // Act
    let first = run(&cassie, &session, READ).is_ok();
    let second = run(&cassie, &session, READ).is_ok();

    // Assert
    assert!(first && second);
    assert_eq!(reuses(&cassie) - before, 1);
}

#[test]
fn should_reject_an_invalid_literal_on_every_execution() {
    // Arrange
    let (cassie, session) = fixture();
    assert!(run(
        &cassie,
        &session,
        "CREATE TABLE admission_rows (title TEXT, flag BOOLEAN)"
    )
    .is_ok());

    // Act
    let first = run(&cassie, &session, READ)
        .err()
        .map(|error| error.sql_state());
    let second = run(&cassie, &session, READ)
        .err()
        .map(|error| error.sql_state());

    // Assert
    assert!(first.is_some(), "the boolean column must reject 'maybe'");
    assert_eq!(second, first);
}

#[test]
fn should_readmit_after_the_referenced_table_is_redefined() {
    // Arrange
    let (cassie, session) = fixture();
    assert!(run(
        &cassie,
        &session,
        "CREATE TABLE admission_rows (title TEXT, flag TEXT)"
    )
    .is_ok());
    assert!(run(&cassie, &session, READ).is_ok());
    assert!(run(&cassie, &session, "DROP TABLE admission_rows").is_ok());
    assert!(run(
        &cassie,
        &session,
        "CREATE TABLE admission_rows (title TEXT, flag BOOLEAN)"
    )
    .is_ok());

    // Act
    let after = run(&cassie, &session, READ);

    // Assert
    assert!(after.is_err(), "the boolean column must reject 'maybe'");
}

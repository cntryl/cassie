//! Statement-cache laws: repeated text parses once, and every input the parse
//! reads (catalog types, search path, transaction-local catalog) keys the reuse.

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_runtime::CassieError;

const FIELD_B: &str = "SELECT ('(1,2)'::pair).b AS b";

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    let executed = cassie.execute_sql(session, sql, vec![]).is_ok();
    assert!(executed, "statement should succeed: {sql}");
}

fn scalar(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<Value, CassieError> {
    cassie
        .execute_sql(session, sql, vec![])
        .map(|result| result.rows()[0][0].clone())
}

fn cache_counts(cassie: &Cassie) -> (u64, u64) {
    let metrics = cassie.metrics();
    let count = |name: &str| {
        metrics["runtime"][name]
            .as_u64()
            .expect("statement cache counter")
    };
    (
        count("statement_cache_hits"),
        count("statement_cache_misses"),
    )
}

/// Refs #1864
#[test]
fn should_release_the_preflight_parse_after_eviction() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT 41 + 1 AS answer";
    let view = cassie
        .preflight_statement_for_session(&session, sql)
        .unwrap();
    let super::Reused::Cached(entry) = &view.0 else {
        panic!("expected a cached parse");
    };
    let owner = std::sync::Arc::downgrade(entry);

    // Act
    cassie.runtime.invalidate_statement_cache();
    let held = owner.upgrade().is_some();
    let raw_sql = view.raw_sql.clone();
    drop(view);

    // Assert
    assert!(held);
    assert_eq!(raw_sql, sql);
    assert!(owner.upgrade().is_none());
}

/// Refs #1864
#[test]
fn should_keep_oversized_preflight_text_out_of_the_shared_view() {
    // Arrange
    let (cassie, session) = fixture();
    let cap = crate::runtime::statement_cache::MAX_CACHED_STATEMENT_BYTES;
    let sql = format!("SELECT 1 /* {} */", "x".repeat(cap));

    // Act
    let view = cassie
        .preflight_statement_for_session(&session, &sql)
        .unwrap();

    // Assert
    assert_eq!(view.raw_sql, sql);
    assert!(matches!(view.0, super::Reused::Uncached(_)));
}

#[test]
fn should_parse_repeated_statement_text_once() {
    // Arrange
    let (cassie, session) = fixture();
    let (hits_before, misses_before) = cache_counts(&cassie);

    // Act
    let first = scalar(&cassie, &session, "SELECT 41 + 1 AS answer").ok();
    let second = scalar(&cassie, &session, "SELECT 41 + 1 AS answer").ok();
    let (hits, misses) = cache_counts(&cassie);

    // Assert
    assert_eq!(first, Some(Value::Int64(42)));
    assert_eq!(second, first);
    assert_eq!((hits - hits_before, misses - misses_before), (1, 1));
}

#[test]
fn should_reparse_statement_text_after_its_type_is_redefined() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "CREATE TYPE pair AS (a INT, b INT)");
    let before = scalar(&cassie, &session, FIELD_B).ok();
    run(&cassie, &session, "DROP TYPE pair");
    run(&cassie, &session, "CREATE TYPE pair AS (b INT, a INT)");

    // Act
    let after = scalar(&cassie, &session, FIELD_B).ok();

    // Assert
    assert_eq!(before, Some(Value::Int64(2)));
    assert_eq!(after, Some(Value::Int64(1)));
}

#[test]
fn should_resolve_statement_text_against_each_session_search_path() {
    // Arrange
    let (cassie, first) = fixture();
    let second = cassie.create_session("tester", None);
    run(&cassie, &first, "CREATE SCHEMA left_types");
    run(&cassie, &first, "CREATE SCHEMA right_types");
    run(
        &cassie,
        &first,
        "CREATE TYPE left_types.pair AS (a INT, b INT)",
    );
    run(
        &cassie,
        &first,
        "CREATE TYPE right_types.pair AS (b INT, a INT)",
    );
    run(&cassie, &first, "SET search_path TO left_types");
    run(&cassie, &second, "SET search_path TO right_types");

    // Act
    let left = scalar(&cassie, &first, FIELD_B).ok();
    let right = scalar(&cassie, &second, FIELD_B).ok();

    // Assert
    assert_eq!(left, Some(Value::Int64(2)));
    assert_eq!(right, Some(Value::Int64(1)));
}

#[test]
fn should_not_reuse_a_parse_that_saw_a_rolled_back_type() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(&cassie, &session, "CREATE TYPE pair AS (a INT, b INT)");
    let inside = scalar(&cassie, &session, FIELD_B).ok();
    run(&cassie, &session, "ROLLBACK");

    // Act
    let after = scalar(&cassie, &session, FIELD_B);

    // Assert
    assert_eq!(inside, Some(Value::Int64(2)));
    assert!(after.is_err(), "the rolled-back type must not resolve");
}

//! A FOREIGN KEY reference to an indexed parent key is proved by one exact
//! lookup, in the same view the referential scan reads: committed rows plus the
//! session's own staged changes.

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::midge::adapter::PublicationControlScope;
use crate::types::Value;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;
use std::time::Instant;

const PARENTS: u64 = 400;

fn memory_fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn fixture() -> (Cassie, CassieSession) {
    let (cassie, session) = memory_fixture();
    run(
        &cassie,
        &session,
        "CREATE TABLE parent (id INT PRIMARY KEY, code TEXT UNIQUE)",
    );
    run(
        &cassie,
        &session,
        "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT REFERENCES parent(id))",
    );
    let values = (1..=PARENTS)
        .map(|id| format!("({id}, 'p{id}')"))
        .collect::<Vec<_>>()
        .join(", ");
    run(
        &cassie,
        &session,
        &format!("INSERT INTO parent VALUES {values}"),
    );
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    let executed = cassie.execute_sql(session, sql, vec![]);
    assert!(
        executed.is_ok(),
        "statement should succeed: {sql}: {executed:?}"
    );
}

fn scanned_entries(cassie: &Cassie, act: impl FnOnce()) -> u64 {
    let before = cassie.midge.query_scan_entries_for_diagnostics();
    act();
    cassie
        .midge
        .query_scan_entries_for_diagnostics()
        .saturating_sub(before)
}

fn is_foreign_key_violation<T>(result: &Result<T, CassieError>) -> bool {
    matches!(result, Err(CassieError::ForeignKeyViolation { .. }))
}

/// Refs #1872.
#[test]
fn should_prove_jsonb_parent_membership_by_the_exact_stored_key() {
    // Arrange
    let (cassie, session) = memory_fixture();
    run(&cassie, &session, "CREATE TABLE p (k JSONB PRIMARY KEY)");
    run(
        &cassie,
        &session,
        r#"INSERT INTO p VALUES ('{"b": 1.00, "a": true}')"#,
    );
    let table = cassie.midge.canonical_collection_name("p");
    let mut lookups = super::ReferenceLookups::new(&cassie, Some(&session));
    let columns = ["k".to_owned()];
    let before = cassie.midge.query_scans_opened_for_diagnostics();

    // Act
    let present = lookups.holds(&table, &columns, &[serde_json::json!({"a": true, "b": 1})]);
    let absent = lookups.holds(&table, &columns, &[serde_json::json!({"a": true, "b": 2})]);

    // Assert
    assert_eq!(present.unwrap(), Some(true));
    assert_eq!(absent.unwrap(), Some(false));
    assert_eq!(cassie.midge.query_scans_opened_for_diagnostics(), before);
}

/// Refs #1872.
#[test]
fn should_check_distinct_jsonb_numbers_before_publishing_returning_rows() {
    // Arrange
    let (cassie, session) = memory_fixture();
    for sql in [
        "CREATE TABLE p (k JSONB PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, k JSONB REFERENCES p(k))",
        "INSERT INTO p VALUES ('1.0000000000000000001')",
    ] {
        run(&cassie, &session, sql);
    }

    // Act
    let rejected = cassie.execute_sql(
        &session,
        "INSERT INTO c VALUES (1, '1.0000000000000000001'), (2, '1.0000000000000000002') RETURNING id",
        vec![],
    );
    let stored = cassie
        .execute_sql(&session, "SELECT id FROM c", vec![])
        .unwrap();

    // Assert
    assert!(is_foreign_key_violation(&rejected), "{rejected:?}");
    assert_eq!(stored.rows(), &[] as &[Vec<Value>]);
}

/// Refs #1872.
#[test]
fn should_resolve_the_reordered_composite_key_after_a_staged_replacement() {
    // Arrange
    let (cassie, session) = memory_fixture();
    for sql in [
        "CREATE TABLE p (tenant INT, k JSONB, PRIMARY KEY (tenant, k))",
        "CREATE TABLE c (id INT PRIMARY KEY, k JSONB, tenant INT, FOREIGN KEY (k, tenant) REFERENCES p(k, tenant))",
        "INSERT INTO p VALUES (1, '1')",
        "BEGIN",
        "SAVEPOINT prior",
        "UPDATE p SET k = '2' WHERE tenant = 1",
    ] {
        run(&cassie, &session, sql);
    }
    let table = cassie.midge.canonical_collection_name("p");
    let columns = ["k".to_owned(), "tenant".to_owned()];
    let holds = |key: i64| {
        super::ReferenceLookups::new(&cassie, Some(&session))
            .holds(
                &table,
                &columns,
                &[serde_json::json!(key), serde_json::json!(1)],
            )
            .unwrap()
    };

    // Act
    let replaced = (holds(1), holds(2));
    let returned = cassie
        .execute_sql(
            &session,
            "INSERT INTO c VALUES (1, '2', 1), (2, '2.0', 1), (3, NULL, 8) RETURNING id",
            vec![],
        )
        .unwrap();
    run(&cassie, &session, "ROLLBACK TO prior");
    let restored = (holds(1), holds(2));
    run(&cassie, &session, "COMMIT");

    // Assert
    assert_eq!(replaced, (Some(false), Some(true)));
    assert_eq!(restored, (Some(true), Some(false)));
    assert_eq!(
        returned.rows(),
        [[Value::Int64(1)], [Value::Int64(2)], [Value::Int64(3)]]
    );
}

fn jsonb_parents() -> (Cassie, CassieSession) {
    let (cassie, session) = memory_fixture();
    for sql in [
        "CREATE TABLE p (id INT PRIMARY KEY, k JSONB UNIQUE)",
        "CREATE TABLE c (k JSONB REFERENCES p(k) DEFERRABLE)",
        "INSERT INTO p VALUES (1, '1.0000000000000000001'), (2, '1.0000000000000000002')",
        "INSERT INTO c VALUES ('1.0000000000000000001')",
    ] {
        run(&cassie, &session, sql);
    }
    (cassie, session)
}

/// Refs #1872.
#[test]
fn should_reject_a_jsonb_parent_update_that_changes_the_exact_key() {
    // Arrange
    let (cassie, session) = jsonb_parents();
    run(
        &cassie,
        &session,
        "UPDATE p SET k = '1.00000000000000000010' WHERE id = 1",
    );

    // Act
    let result = cassie.execute_sql(
        &session,
        "UPDATE p SET k = '1.0000000000000000003' WHERE id = 1",
        vec![],
    );

    // Assert
    assert_eq!(result.unwrap_err().sql_state(), "23503");
}

/// Refs #1872.
#[test]
fn should_allow_deleting_a_jsonb_parent_with_a_distinct_exact_key() {
    // Arrange
    let (cassie, session) = jsonb_parents();

    // Act
    let deleted = cassie.execute_sql(&session, "DELETE FROM p WHERE id = 2", vec![]);

    // Assert
    assert_eq!(deleted.unwrap().command(), "DELETE 1");
}

/// Refs #1872.
#[test]
fn should_recheck_the_exact_jsonb_parent_key_at_deferred_commit() {
    // Arrange
    let (cassie, session) = jsonb_parents();
    for sql in [
        "BEGIN",
        "SET CONSTRAINTS ALL DEFERRED",
        "UPDATE p SET k = '1.0000000000000000003' WHERE id = 1",
    ] {
        run(&cassie, &session, sql);
    }

    // Act
    let result = cassie.execute_sql(&session, "COMMIT", vec![]);

    // Assert
    assert_eq!(result.unwrap_err().sql_state(), "23503");
}

/// Refs #1872.
#[test]
fn should_report_the_first_missing_foreign_key_in_child_order() {
    // Arrange
    let (cassie, session) = memory_fixture();
    for sql in [
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, parent_id INT CONSTRAINT child_parent REFERENCES p(id))",
        "INSERT INTO p VALUES (1)",
    ] {
        run(&cassie, &session, sql);
    }

    // Act
    let rejected = cassie.execute_sql(
        &session,
        "INSERT INTO c VALUES (1, 1), (2, 9), (3, 4), (4, 9)",
        vec![],
    );

    // Assert
    let Err(CassieError::ForeignKeyViolation {
        constraint,
        detail: Some(detail),
        ..
    }) = rejected
    else {
        panic!("expected missing parent: {rejected:?}");
    };
    assert_eq!(constraint, "child_parent");
    assert!(detail.contains("(parent_id)=(9)"), "{detail}");
}

/// Refs #1872.
#[test]
fn should_release_parent_lookup_memory_on_cancellation() {
    // Arrange
    let (cassie, session) = memory_fixture();
    run(
        &cassie,
        &session,
        "CREATE TABLE p (k TEXT PRIMARY KEY, unused TEXT)",
    );
    run(
        &cassie,
        &session,
        "INSERT INTO p VALUES ('x', repeat('z', 8192))",
    );
    let table = cassie.midge.canonical_collection_name("p");
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &cassie.runtime.limits(),
        Instant::now(),
        cancellation.clone(),
    );
    let mut lookups = super::ReferenceLookups::new(&cassie, Some(&session));
    let key = [serde_json::json!("x")];
    let columns = ["k".to_owned()];
    let _scope = PublicationControlScope::enter(Some(&controls));
    let before = cassie.midge.query_scans_opened_for_diagnostics();

    // Act
    cancellation.cancel();
    let result = lookups.holds(&table, &columns, &key);
    drop(lookups);

    // Assert
    assert!(
        matches!(result, Err(CassieError::QueryCanceled)),
        "{result:?}"
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(cassie.midge.query_scans_opened_for_diagnostics(), before);
}

#[test]
fn should_prove_a_primary_key_reference_without_scanning_the_parent() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let scanned = scanned_entries(&cassie, || {
        run(&cassie, &session, "INSERT INTO child VALUES (1, 250)");
    });

    // Assert
    assert!(
        scanned < PARENTS,
        "one exact parent lookup must not scan all {PARENTS} parents; scanned {scanned}"
    );
}

#[test]
fn should_reject_a_missing_primary_key_reference_without_scanning_the_parent() {
    // Arrange
    let (cassie, session) = fixture();
    let mut result = None;

    // Act
    let scanned = scanned_entries(&cassie, || {
        result = Some(cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 9999)", vec![]));
    });

    // Assert
    assert!(is_foreign_key_violation(&result.expect("insert ran")));
    assert!(scanned < PARENTS, "scanned {scanned}");
}

#[test]
fn should_accept_a_parent_staged_earlier_in_the_same_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(
        &cassie,
        &session,
        "INSERT INTO parent VALUES (9000, 'staged')",
    );

    // Act
    let inserted = cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 9000)", vec![]);

    // Assert
    assert!(inserted.is_ok(), "{inserted:?}");
    run(&cassie, &session, "COMMIT");
}

#[test]
fn should_reject_a_parent_deleted_earlier_in_the_same_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(&cassie, &session, "DELETE FROM parent WHERE id = 7");

    // Act
    let inserted = cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 7)", vec![]);

    // Assert
    assert!(is_foreign_key_violation(&inserted));
    run(&cassie, &session, "ROLLBACK");
}

#[test]
fn should_reject_a_parent_key_updated_away_earlier_in_the_same_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, "BEGIN");
    run(
        &cassie,
        &session,
        "UPDATE parent SET id = 8000 WHERE id = 8",
    );

    // Act
    let new_key = cassie.execute_sql(&session, "INSERT INTO child VALUES (2, 8000)", vec![]);
    let old_key = cassie.execute_sql(&session, "INSERT INTO child VALUES (1, 8)", vec![]);

    // Assert
    assert!(is_foreign_key_violation(&old_key));
    assert!(new_key.is_ok(), "{new_key:?}");
    run(&cassie, &session, "ROLLBACK");
}

#[test]
fn should_validate_a_reference_to_a_unique_parent_column() {
    // Arrange
    let (cassie, session) = fixture();
    run(
        &cassie,
        &session,
        "CREATE TABLE tagged (id INT PRIMARY KEY, code TEXT REFERENCES parent(code))",
    );

    // Act
    let present = cassie.execute_sql(&session, "INSERT INTO tagged VALUES (1, 'p3')", vec![]);
    let missing = cassie.execute_sql(&session, "INSERT INTO tagged VALUES (2, 'zz')", vec![]);

    // Assert
    assert!(present.is_ok(), "{present:?}");
    assert!(is_foreign_key_violation(&missing));
}

//! Open issues of projection versions: each test shows the right answers.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cntryl_midge::{TransactionMode, WriteOptions};

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, Vec::new())
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

/// Stores a wrong hash for the first row of `version`.
fn corrupt_row_hash(cassie: &Cassie, version: &str) {
    let collection = crate::support_sql::canonical_test_collection(cassie, version);
    let mut hash = cassie
        .midge
        .list_row_hashes(&collection)
        .expect("row hashes")[0]
        .clone();
    hash.digest = "0".repeat(32);
    let (key, value) = hash.stored_entry().expect("row hash entry");
    let mut transaction = cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("storage transaction");
    transaction.put(key, value, None).expect("store row hash");
    transaction
        .commit(WriteOptions::sync())
        .expect("commit row hash");
}

/// Refs #2601.
#[test]
fn should_refuse_to_activate_a_version_whose_verification_failed() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE t (id INT PRIMARY KEY, title TEXT)",
        "INSERT INTO t VALUES (1, 'alpha')",
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, title FROM t",
        "ALTER MATERIALIZED PROJECTION p BUILD VERSION",
    ] {
        run(&cassie, &session, statement);
    }
    corrupt_row_hash(&cassie, "__cassie_projection_p_v2");
    let report = run(
        &cassie,
        &session,
        "VERIFY PROJECTION p VERSION v2 MODE full",
    );
    assert_eq!(report[0][0], Value::String("failed".to_owned()));

    // Act
    let activation = cassie.execute_sql(
        &session,
        "ALTER MATERIALIZED PROJECTION p ACTIVATE VERSION v2",
        Vec::new(),
    );

    // Assert
    assert!(
        activation.is_err(),
        "version v2 was activated after its verification failed"
    );
}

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

/// Stores a wrong hash for the first row of `version` and returns the right one.
fn corrupt_row_hash(cassie: &Cassie, version: &str) -> String {
    let collection = crate::support_sql::canonical_test_collection(cassie, version);
    let right = cassie
        .midge
        .list_row_hashes(&collection)
        .expect("row hashes")[0]
        .digest
        .clone();
    store_first_row_hash(cassie, version, "0".repeat(32));
    right
}

/// Stores `digest` as the hash of the first row of `version`.
fn store_first_row_hash(cassie: &Cassie, version: &str, digest: String) {
    let collection = crate::support_sql::canonical_test_collection(cassie, version);
    let mut hash = cassie
        .midge
        .list_row_hashes(&collection)
        .expect("row hashes")[0]
        .clone();
    hash.digest = digest;
    let (key, value) = hash.stored_entry().expect("row hash entry");
    let mut transaction = cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("storage transaction");
    transaction.put(key, value, None).expect("store row hash");
    transaction
        .commit(WriteOptions::strict())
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
    let _right = corrupt_row_hash(&cassie, "__cassie_projection_p_v2");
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

/// A server with the projection `p` of `t` and a built second version.
fn two_versions(column_type: &str, value: &str) -> (Cassie, CassieSession) {
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    let session = cassie.create_session("tester", None);
    for statement in [
        format!("CREATE TABLE t (id INT PRIMARY KEY, a {column_type})"),
        format!("INSERT INTO t VALUES (1, {value}), (2, {value})"),
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, a FROM t".to_owned(),
        "ALTER MATERIALIZED PROJECTION p BUILD VERSION".to_owned(),
    ] {
        run(&cassie, &session, &statement);
    }
    (cassie, session)
}

const VERIFY_V2: &str = "VERIFY PROJECTION p VERSION v2 MODE full";
const ACTIVE: &str =
    "SELECT version_id FROM pg_catalog.pg_projection_versions WHERE state = 'active'";

/// Refs #2601. The refused activation changes nothing, and `UNSAFE` overrides it.
#[test]
fn should_keep_the_active_version_until_unsafe_overrides_a_failed_verification() {
    // Arrange
    let (cassie, session) = two_versions("TEXT", "'alpha'");
    let _right = corrupt_row_hash(&cassie, "__cassie_projection_p_v2");
    run(&cassie, &session, VERIFY_V2);
    let activate = "ALTER MATERIALIZED PROJECTION p ACTIVATE VERSION v2";

    // Act
    let _refused = cassie.execute_sql(&session, activate, Vec::new());
    let kept = run(&cassie, &session, ACTIVE);
    let forced = cassie.execute_sql(&session, &format!("{activate} UNSAFE"), Vec::new());

    // Assert
    assert_eq!(kept, [[Value::String("v1".to_owned())]]);
    assert!(forced.is_ok(), "{:?}", forced.err());
    assert_eq!(
        run(&cassie, &session, ACTIVE),
        [[Value::String("v2".to_owned())]]
    );
}

/// Refs #2601.
#[test]
fn should_activate_a_version_that_a_later_verification_passes() {
    // Arrange
    let (cassie, session) = two_versions("TEXT", "'alpha'");
    let right = corrupt_row_hash(&cassie, "__cassie_projection_p_v2");
    let failed = run(&cassie, &session, VERIFY_V2);
    store_first_row_hash(&cassie, "__cassie_projection_p_v2", right);
    let verified = run(&cassie, &session, VERIFY_V2);

    // Act
    let activation = cassie.execute_sql(
        &session,
        "ALTER MATERIALIZED PROJECTION p ACTIVATE VERSION v2",
        Vec::new(),
    );

    // Assert
    assert_eq!(failed[0][0], Value::String("failed".to_owned()));
    assert_eq!(verified[0][0], Value::String("verified".to_owned()));
    assert!(activation.is_ok(), "{:?}", activation.err());
}

/// Refs #2600. A damaged row is still found, and only that row.
#[test]
fn should_report_only_the_damaged_row_of_a_timestamp_projection() {
    // Arrange
    let (cassie, session) = two_versions("TIMESTAMP", "'2026-01-01 05:00:00'");
    let _right = corrupt_row_hash(&cassie, "__cassie_projection_p_v2");

    // Act
    let report = run(&cassie, &session, VERIFY_V2);

    // Assert
    assert_eq!(report[0][0], Value::String("failed".to_owned()));
    assert_eq!(report[0][3], Value::Int64(1), "mismatched rows");
}

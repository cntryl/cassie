//! Repeated typed scans of an unchanged table read the lane cache, and every
//! committed or own-transaction change is visible exactly as without it.
use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;

/// The parity workloads' shape: a filtered aggregate over a typed scan.
const SUMMARY: &str = "SELECT count(*), sum(qty) FROM lane_rows WHERE qty BETWEEN -1000 AND 1000";

fn fixture() -> (Cassie, CassieSession) {
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    // The result cache would answer repeated statements before any scan.
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE lane_rows (id TEXT PRIMARY KEY, qty BIGINT NOT NULL)",
        "INSERT INTO lane_rows VALUES ('a', 1), ('b', 2), ('c', 3)",
    ] {
        run(&cassie, &session, statement);
    }
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn summary(cassie: &Cassie, session: &CassieSession) -> String {
    let result = cassie
        .execute_sql(session, SUMMARY, vec![])
        .expect("summary");
    let rows = result.rows();
    let text = |value: &Value| match value {
        Value::Int64(number) => number.to_string(),
        Value::Null => "null".to_owned(),
        other => panic!("unexpected summary value {other:?}"),
    };
    match rows.first().map(Vec::as_slice) {
        Some([count, sum]) if rows.len() == 1 => format!("{}:{}", text(count), text(sum)),
        _ => panic!("unexpected summary rows {rows:?}"),
    }
}

/// Scans twice so the second, unchanged scan fills the cache.
fn cache_table(cassie: &Cassie, session: &CassieSession) {
    summary(cassie, session);
    summary(cassie, session);
}

fn hits(cassie: &Cassie) -> u64 {
    cassie.metrics()["storage"]["lane_cache"]["hits"]
        .as_u64()
        .expect("lane cache hits")
}

#[test]
fn should_serve_repeated_scans_of_an_unchanged_table_from_the_lane_cache() {
    // Arrange
    let (cassie, session) = fixture();
    cache_table(&cassie, &session);

    // Act
    let cached = summary(&cassie, &session);

    // Assert
    assert_eq!(cached, "3:6");
    assert!(hits(&cassie) >= 1, "the third scan reads cached lanes");
}

#[test]
fn should_read_committed_changes_to_a_cached_table() {
    // Arrange
    let (cassie, session) = fixture();
    let changes = [
        ("UPDATE lane_rows SET qty = 10 WHERE id = 'a'", "3:15"),
        ("DELETE FROM lane_rows WHERE id = 'b'", "2:13"),
        ("INSERT INTO lane_rows VALUES ('d', 4)", "3:17"),
        ("TRUNCATE lane_rows", "0:null"),
    ];

    // Act
    let observed = changes
        .iter()
        .map(|(statement, _)| {
            cache_table(&cassie, &session);
            run(&cassie, &session, statement);
            summary(&cassie, &session)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = changes
        .iter()
        .map(|(_, summary)| *summary)
        .collect::<Vec<_>>();
    assert_eq!(observed, expected);
}

#[test]
fn should_read_a_recreated_table_instead_of_its_cached_predecessor() {
    // Arrange
    let (cassie, session) = fixture();
    cache_table(&cassie, &session);

    // Act
    run(&cassie, &session, "DROP TABLE lane_rows");
    run(
        &cassie,
        &session,
        "CREATE TABLE lane_rows (id TEXT PRIMARY KEY, qty BIGINT NOT NULL)",
    );
    run(&cassie, &session, "INSERT INTO lane_rows VALUES ('z', 100)");
    let recreated = summary(&cassie, &session);

    // Assert
    assert_eq!(recreated, "1:100");
}

#[test]
fn should_read_own_uncommitted_rows_over_a_cached_table() {
    // Arrange
    let (cassie, session) = fixture();
    cache_table(&cassie, &session);

    // Act
    run(&cassie, &session, "BEGIN");
    run(&cassie, &session, "INSERT INTO lane_rows VALUES ('d', 4)");
    let inside = summary(&cassie, &session);
    run(&cassie, &session, "ROLLBACK");
    let after = summary(&cassie, &session);

    // Assert
    assert_eq!((inside.as_str(), after.as_str()), ("4:10", "3:6"));
}

#[test]
fn should_keep_a_repeatable_read_snapshot_over_lanes_cached_after_a_commit() {
    // Arrange
    let (cassie, writer) = fixture();
    let reader = cassie.create_session("tester", None);
    run(&cassie, &reader, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    let first = summary(&cassie, &reader);
    run(&cassie, &writer, "INSERT INTO lane_rows VALUES ('d', 4)");
    cache_table(&cassie, &writer);
    let committed = summary(&cassie, &writer);

    // Act
    let repeated = summary(&cassie, &reader);
    run(&cassie, &reader, "COMMIT");

    // Assert
    assert_eq!(
        (first.as_str(), committed.as_str(), repeated.as_str()),
        ("3:6", "4:10", "3:6")
    );
}

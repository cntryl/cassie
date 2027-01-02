//! A chain of cascading rows that is longer than a thread could follow with one
//! call for each row.

use cassie::types::Value;
use cassie_test_support::support_sql_fixture::{sql_fixture, SqlFixture};

const ROWS: i64 = 400;
const STACK_BYTES: usize = 1024 * 1024;
const CHILD_MARKER: &str = "CASSIE_TEST_LONG_CASCADE_CHAIN_CHILD";

/// Runs the test `name` of this file again in a process of its own, because a
/// stack that overflows ends the process. Returns `None` in that process.
fn outcome_in_own_process(name: &str) -> Option<std::process::Output> {
    if std::env::var_os(CHILD_MARKER).is_some() {
        return None;
    }
    let name = format!("long_cascade_chain::{name}");
    std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", name.as_str(), "--nocapture", "--test-threads=1"])
        .env(CHILD_MARKER, "1")
        .output()
        .map(Some)
        .expect("run the chain in its own process")
}

fn assert_own_process_succeeded(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(log.contains("1 passed"), "the test did not run: {log}");
}

/// Each row refers to the one before it, through the id and the tenant.
fn chain() -> SqlFixture {
    sql_fixture(
        "fk-long-chain",
        &[
            "CREATE TABLE t (id INT, tenant INT, parent INT, PRIMARY KEY (id, tenant), \
             FOREIGN KEY (parent, tenant) REFERENCES t (id, tenant) \
             ON DELETE CASCADE ON UPDATE CASCADE)",
            "CREATE INDEX t_parent ON t (parent)",
            &format!(
                "INSERT INTO t SELECT i, 1, NULLIF(i - 1, 0) FROM generate_series(1, {ROWS}) AS g(i)"
            ),
        ],
    )
}

/// Runs `sql` on a thread with a small stack.
fn run_on_small_stack(fixture: &SqlFixture, sql: &str) -> Result<(), String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || fixture.execute(sql).map(drop))
            .expect("start the thread")
            .join()
            .expect("the statement does not panic")
            .map_err(|error| error.to_string())
    })
}

/// Refs #2879.
#[test]
fn should_delete_a_long_cascade_chain_on_a_small_stack() {
    // Arrange
    let name = "should_delete_a_long_cascade_chain_on_a_small_stack";
    if let Some(output) = outcome_in_own_process(name) {
        assert_own_process_succeeded(&output);
        return;
    }
    let fixture = chain();

    // Act
    let deleted = run_on_small_stack(&fixture, "DELETE FROM t WHERE id = 1");

    // Assert
    assert_eq!(deleted, Ok(()));
    assert_eq!(fixture.rows("SELECT count(*) FROM t"), [[Value::Int64(0)]]);
}

/// Refs #2879.
#[test]
fn should_update_a_long_cascade_chain_on_a_small_stack() {
    // Arrange
    let name = "should_update_a_long_cascade_chain_on_a_small_stack";
    if let Some(output) = outcome_in_own_process(name) {
        assert_own_process_succeeded(&output);
        return;
    }
    let fixture = chain();

    // Act
    let updated = run_on_small_stack(&fixture, "UPDATE t SET tenant = 2 WHERE id = 1");

    // Assert
    assert_eq!(updated, Ok(()));
    assert_eq!(
        fixture.rows("SELECT count(*) FROM t WHERE tenant = 2"),
        [[Value::Int64(ROWS)]]
    );
}

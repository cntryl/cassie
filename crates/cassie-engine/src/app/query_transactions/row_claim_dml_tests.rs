//! READ COMMITTED row ownership applies to DELETE and MERGE as it does to UPDATE.

use super::repeatable_write_tests::wait_for_row_or_cleanup;
use super::*;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

const KEYLESS: &str = "CREATE TABLE t (id INT, n INT)";
const KEYED: &str = "CREATE TABLE t (id INT PRIMARY KEY, n INT)";
const MERGE_INCREMENT: &str = "MERGE INTO t USING (SELECT 1 AS id) s ON t.id = s.id \
     WHEN MATCHED THEN UPDATE SET n = t.n + 1";
const UPDATE_INCREMENT: &str = "UPDATE t SET n = n + 1 WHERE id = 1";
const DELETE_ROW: &str = "DELETE FROM t WHERE id = 1";

/// The owner stages `owner_sql`; the waiter runs `waiter_sql` and must block on the
/// owned row until the owner commits. Returns the final committed rows.
fn run_blocked_writer(
    ddl: &str,
    owner_sql: &'static str,
    waiter_sql: &'static str,
    waiter_explicit: bool,
) -> Vec<Vec<Value>> {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie.execute_sql(&setup, ddl, Vec::new()).expect("table");
    cassie
        .execute_sql(&setup, "INSERT INTO t VALUES (1, 0)", Vec::new())
        .expect("seed row");
    let owner = cassie.create_session("owner", None);
    let waiter = cassie.create_session("waiter", None);
    cassie
        .execute_sql(&owner, "BEGIN", Vec::new())
        .expect("owner begin");
    if waiter_explicit {
        cassie
            .execute_sql(&waiter, "BEGIN", Vec::new())
            .expect("waiter begin");
    }
    cassie
        .execute_sql(&owner, owner_sql, Vec::new())
        .expect("owner stages write");
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();
    let worker = std::thread::spawn(move || {
        worker_cassie
            .execute_sql(&waiter, waiter_sql, Vec::new())
            .expect("waiter write after owner commit");
        if waiter_explicit {
            worker_cassie
                .execute_sql(&waiter, "COMMIT", Vec::new())
                .expect("waiter commit");
        }
    });
    let worker = wait_for_row_or_cleanup(&wait_reached_rx, &cassie, &owner, worker, None);
    assert!(
        !worker.is_finished(),
        "waiter completed before owner commit"
    );
    cassie
        .execute_sql(&owner, "COMMIT", Vec::new())
        .expect("owner commit");
    worker.join().expect("waiter worker");
    cassie
        .execute_sql(&setup, "SELECT id, n FROM t ORDER BY id", Vec::new())
        .expect("final rows")
        .rows()
        .to_vec()
}

fn row(id: i64, n: i64) -> Vec<Value> {
    vec![Value::Int64(id), Value::Int64(n)]
}

#[test]
fn should_wait_for_update_owner_before_explicit_delete_on_keyless_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYLESS, UPDATE_INCREMENT, DELETE_ROW);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, Vec::<Vec<Value>>::new());
}

#[test]
fn should_wait_for_update_owner_before_autocommit_delete_on_keyless_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYLESS, UPDATE_INCREMENT, DELETE_ROW);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, false);

    // Assert
    assert_eq!(rows, Vec::<Vec<Value>>::new());
}

#[test]
fn should_wait_for_update_owner_before_explicit_delete_on_keyed_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYED, UPDATE_INCREMENT, DELETE_ROW);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, Vec::<Vec<Value>>::new());
}

#[test]
fn should_wait_for_delete_owner_before_explicit_update_on_keyless_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYLESS, DELETE_ROW, UPDATE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, Vec::<Vec<Value>>::new());
}

#[test]
fn should_wait_for_merge_owner_before_explicit_update_on_keyless_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYLESS, MERGE_INCREMENT, UPDATE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, vec![row(1, 2)]);
}

#[test]
fn should_wait_for_update_owner_before_explicit_merge_on_keyless_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYLESS, UPDATE_INCREMENT, MERGE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, vec![row(1, 2)]);
}

#[test]
fn should_wait_for_update_owner_before_explicit_merge_on_keyed_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYED, UPDATE_INCREMENT, MERGE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, vec![row(1, 2)]);
}

#[test]
fn should_wait_for_merge_owner_before_explicit_update_on_keyed_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYED, MERGE_INCREMENT, UPDATE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, true);

    // Assert
    assert_eq!(rows, vec![row(1, 2)]);
}

#[test]
fn should_wait_for_update_owner_before_autocommit_update_on_keyless_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYLESS, UPDATE_INCREMENT, UPDATE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, false);

    // Assert
    assert_eq!(rows, vec![row(1, 2)]);
}

#[test]
fn should_wait_for_update_owner_before_autocommit_update_on_keyed_table() {
    // Arrange
    let (ddl, owner, waiter) = (KEYED, UPDATE_INCREMENT, UPDATE_INCREMENT);

    // Act
    let rows = run_blocked_writer(ddl, owner, waiter, false);

    // Assert
    assert_eq!(rows, vec![row(1, 2)]);
}

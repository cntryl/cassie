//! READ COMMITTED row ownership applies to DELETE and MERGE as it does to UPDATE.

use super::repeatable_write_tests::{run_blocked_update, wait_for_row_or_cleanup};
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

#[test]
fn should_skip_a_newly_eligible_delete_target_after_a_row_wait() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_hits (id INT PRIMARY KEY, hits INT)",
        "INSERT INTO rc_hits VALUES (1, 9), (2, 10)",
        "BEGIN",
        "UPDATE rc_hits SET hits = hits + 1",
    ];

    // Act
    let (cassie, owner, deleted) =
        run_blocked_update(&setup, "DELETE FROM rc_hits WHERE hits = 10");
    let rows = cassie
        .execute_sql(&owner, "SELECT id, hits FROM rc_hits ORDER BY id", vec![])
        .expect("committed rows");

    // Assert
    assert_eq!(deleted.command(), "DELETE 0");
    assert_eq!(rows.rows(), &[row(1, 10), row(2, 11)]);
}

#[test]
fn should_keep_delete_using_sources_on_the_statement_start_view() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_delete_target (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE rc_delete_source (id INT PRIMARY KEY, allowed BOOLEAN)",
        "INSERT INTO rc_delete_target VALUES (1, 0)",
        "INSERT INTO rc_delete_source VALUES (1, true)",
        "BEGIN",
        "UPDATE rc_delete_target SET n = n + 1",
        "UPDATE rc_delete_source SET allowed = false",
    ];

    // Act
    let (cassie, owner, deleted) = run_blocked_update(
        &setup,
        "DELETE FROM rc_delete_target t USING rc_delete_source s \
         WHERE t.id = s.id AND s.allowed",
    );
    let rows = cassie
        .execute_sql(&owner, "SELECT id FROM rc_delete_target", vec![])
        .expect("committed target rows");

    // Assert
    assert_eq!(deleted.command(), "DELETE 1");
    assert_eq!(rows.rows(), &[] as &[Vec<Value>]);
}

#[test]
fn should_skip_delete_using_when_its_original_pair_no_longer_matches() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_using_pair (id INT PRIMARY KEY, k INT)",
        "INSERT INTO rc_using_pair VALUES (1, 1)",
        "BEGIN",
        "UPDATE rc_using_pair SET k = 2 WHERE id = 1",
    ];

    // Act
    let (cassie, owner, deleted) = run_blocked_update(
        &setup,
        "DELETE FROM rc_using_pair t USING (VALUES (1), (2)) s(k) WHERE t.k = s.k",
    );
    let rows = cassie
        .execute_sql(&owner, "SELECT id, k FROM rc_using_pair", vec![])
        .expect("committed target row");

    // Assert
    assert_eq!(deleted.command(), "DELETE 0");
    assert_eq!(rows.rows(), &[row(1, 2)]);
}

#[test]
fn should_use_the_original_merge_source_after_the_target_owner_commits() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_merge_target (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE rc_merge_source (id INT PRIMARY KEY, delta INT)",
        "INSERT INTO rc_merge_target VALUES (1, 0)",
        "INSERT INTO rc_merge_source VALUES (1, 1)",
        "BEGIN",
        "UPDATE rc_merge_target SET n = n + 1",
        "UPDATE rc_merge_source SET delta = 100",
    ];

    // Act
    let (cassie, owner, merged) = run_blocked_update(
        &setup,
        "MERGE INTO rc_merge_target t USING rc_merge_source s ON t.id = s.id \
         WHEN MATCHED THEN UPDATE SET n = t.n + s.delta",
    );
    let rows = cassie
        .execute_sql(&owner, "SELECT id, n FROM rc_merge_target", vec![])
        .expect("committed target row");

    // Assert
    assert_eq!(merged.command(), "MERGE 1");
    assert_eq!(rows.rows(), &[row(1, 2)]);
}

#[test]
fn should_keep_a_merge_target_from_matching_a_different_source_tuple_after_wait() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_merge_pair (id INT PRIMARY KEY, k INT, n INT)",
        "INSERT INTO rc_merge_pair VALUES (1, 1, 0)",
        "BEGIN",
        "UPDATE rc_merge_pair SET k = 2 WHERE id = 1",
    ];

    // Act
    let (cassie, owner, merged) = run_blocked_update(
        &setup,
        "MERGE INTO rc_merge_pair t USING (VALUES (1, 1), (2, 100)) s(k, delta) \
         ON t.k = s.k WHEN MATCHED THEN UPDATE SET n = t.n + s.delta",
    );
    let rows = cassie
        .execute_sql(
            &owner,
            "SELECT k, n FROM rc_merge_pair WHERE id = 1",
            vec![],
        )
        .expect("committed target row");

    // Assert
    assert_eq!(merged.command(), "MERGE 0");
    assert_eq!(rows.rows(), &[row(2, 0)]);
}

#[test]
fn should_reclassify_a_merge_target_whose_original_join_stops_matching() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_merge_pair (id INT PRIMARY KEY, k INT, n INT)",
        "INSERT INTO rc_merge_pair VALUES (1, 1, 0)",
        "BEGIN",
        "UPDATE rc_merge_pair SET k = 2 WHERE id = 1",
    ];

    // Act
    let (cassie, owner, merged) = run_blocked_update(
        &setup,
        "MERGE INTO rc_merge_pair t USING (VALUES (1, 1), (2, 100)) s(k, delta) \
         ON t.k = s.k WHEN MATCHED THEN UPDATE SET n = t.n + s.delta \
         WHEN NOT MATCHED BY SOURCE THEN UPDATE SET n = 500",
    );
    let rows = cassie
        .execute_sql(
            &owner,
            "SELECT k, n FROM rc_merge_pair WHERE id = 1",
            vec![],
        )
        .expect("committed target row");

    // Assert
    assert_eq!(merged.command(), "MERGE 1");
    assert_eq!(rows.rows(), &[row(2, 500)]);
}

#[test]
fn should_recheck_a_modifying_cte_target_without_advancing_its_outer_view() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_cte_target (id INT PRIMARY KEY, n INT)",
        "INSERT INTO rc_cte_target VALUES (1, 0)",
        "BEGIN",
        "UPDATE rc_cte_target SET n = n + 1 WHERE id = 1",
    ];

    // Act
    let (cassie, owner, updated) = run_blocked_update(
        &setup,
        "WITH updated AS (UPDATE rc_cte_target SET n = n + 1 WHERE id = 1 RETURNING n) \
         SELECT u.n, t.n FROM updated AS u CROSS JOIN rc_cte_target AS t WHERE t.id = 1",
    );
    let rows = cassie
        .execute_sql(&owner, "SELECT id, n FROM rc_cte_target", vec![])
        .expect("committed target row");

    // Assert
    assert_eq!(updated.rows(), &[row(2, 0)]);
    assert_eq!(rows.rows(), &[row(1, 2)]);
}

const JOINED_UPDATE_PAIR_SETUP: [&str; 6] = [
    "CREATE TABLE cte_pair_target (id INT PRIMARY KEY, k INT, n INT)",
    "CREATE TABLE cte_pair_source (k INT PRIMARY KEY, delta INT)",
    "INSERT INTO cte_pair_target VALUES (1, 1, 0), (2, 2, 0)",
    "INSERT INTO cte_pair_source VALUES (1, 10), (2, 100)",
    "BEGIN",
    "UPDATE cte_pair_target SET k = 2, n = 5 WHERE id = 1",
];

#[test]
fn should_recheck_a_modifying_cte_target_with_its_original_source_tuple() {
    // Arrange
    let update = "WITH affected AS (
             UPDATE cte_pair_target t SET n = t.n + s.delta
             FROM cte_pair_source s WHERE t.id = 1 AND t.k = s.k
             RETURNING t.id AS id, t.n AS n
         ) SELECT id, n FROM affected";

    // Act
    let (cassie, session, result) =
        super::repeatable_write_tests::run_blocked_update(&JOINED_UPDATE_PAIR_SETUP, update);

    // Assert
    assert_eq!(result.rows(), &[] as &[Vec<Value>]);
    let stored = cassie
        .execute_sql(
            &session,
            "SELECT k, n FROM cte_pair_target WHERE id = 1",
            Vec::new(),
        )
        .expect("read current target");
    assert_eq!(stored.rows(), &[vec![Value::Int64(2), Value::Int64(5)]]);
}

#[test]
fn should_skip_a_joined_update_when_its_original_pair_no_longer_matches() {
    // Arrange
    let update = "UPDATE cte_pair_target t SET n = t.n + s.delta
        FROM cte_pair_source s WHERE t.id = 1 AND t.k = s.k RETURNING t.n";

    // Act
    let (cassie, session, result) =
        super::repeatable_write_tests::run_blocked_update(&JOINED_UPDATE_PAIR_SETUP, update);

    // Assert
    assert_eq!(result.command(), "UPDATE 0");
    let stored = cassie
        .execute_sql(
            &session,
            "SELECT k, n FROM cte_pair_target WHERE id = 1",
            Vec::new(),
        )
        .expect("read current target");
    assert_eq!(stored.rows(), &[vec![Value::Int64(2), Value::Int64(5)]]);
}

#[test]
fn should_delete_fresh_committed_and_staged_rows_after_a_row_wait() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let owner = cassie.create_session("owner", None);
    let waiter = cassie.create_session("waiter", None);
    for sql in [
        "CREATE TABLE delete_wait (id INT PRIMARY KEY, n INT)",
        "INSERT INTO delete_wait VALUES (1, 10)",
        "BEGIN",
        "UPDATE delete_wait SET n = 11 WHERE id = 1",
    ] {
        cassie
            .execute_sql(&owner, sql, vec![])
            .expect("owner setup");
    }
    for sql in ["BEGIN", "INSERT INTO delete_wait VALUES (2, 20)"] {
        cassie
            .execute_sql(&waiter, sql, vec![])
            .expect("waiter setup");
    }
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        let deleted = worker_cassie
            .execute_sql(
                &waiter,
                "DELETE FROM delete_wait WHERE id <= 2 RETURNING id, n",
                vec![],
            )
            .expect("delete after the owner commits");
        worker_cassie
            .execute_sql(&waiter, "COMMIT", vec![])
            .expect("waiter commit");
        deleted
    });
    let worker = wait_for_row_or_cleanup(&wait_reached_rx, &cassie, &owner, worker, None);
    cassie
        .execute_sql(&owner, "COMMIT", vec![])
        .expect("owner commit");
    let deleted = worker.join().expect("waiter worker");
    let mut rows = deleted.rows().to_vec();
    rows.sort_by_key(|row| row[0].as_i64());

    // Assert
    assert_eq!(deleted.command(), "DELETE 2");
    assert_eq!(rows, vec![row(1, 11), row(2, 20)]);
    let remaining = cassie
        .execute_sql(&owner, "SELECT id FROM delete_wait", vec![])
        .expect("remaining committed rows");
    assert!(remaining.rows().is_empty());
}

use std::cell::RefCell;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

const BASE_QUERY: &str = "SELECT amount FROM freshness_source ORDER BY amount";
const CONCURRENT_INSERT: &str = "INSERT INTO freshness_source VALUES (20)";
const REFRESH: &str = "REFRESH MATERIALIZED PROJECTION freshness_projection";
const HANDOFF_DEADLINE: Duration = Duration::from_secs(5);

thread_local! {
    static AFTER_DEFINING_SCAN: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

pub(super) fn after_defining_scan() {
    let hook = AFTER_DEFINING_SCAN.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .expect(sql)
        .rows()
        .to_vec()
}

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("setup", None);
    for sql in [
        "CREATE TABLE freshness_source (amount INT)",
        "INSERT INTO freshness_source VALUES (10)",
        "CREATE MATERIALIZED PROJECTION freshness_projection WITH (analytical = true) \
         AS SELECT amount FROM freshness_source",
    ] {
        execute(&cassie, &session, sql);
    }
    (cassie, session)
}

#[test]
fn should_keep_new_base_rows_visible_after_building_an_inactive_projection_version() {
    // Arrange
    let (cassie, session) = fixture();
    execute(&cassie, &session, CONCURRENT_INSERT);

    // Act
    execute(
        &cassie,
        &session,
        "ALTER MATERIALIZED PROJECTION freshness_projection BUILD VERSION",
    );
    let rows = execute(&cassie, &session, BASE_QUERY);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(10)], vec![Value::Int64(20)]]);
}

#[test]
fn should_keep_base_rows_committed_between_projection_scan_and_generation_capture() {
    // Arrange
    let (cassie, writer) = fixture();
    let (scanned_tx, scanned_rx) = mpsc::channel();
    let (committed_tx, committed_rx) = mpsc::channel();

    // Act
    thread::scope(|scope| {
        let refresher = &cassie;
        let handle = scope.spawn(move || {
            let session = refresher.create_session("refresher", None);
            AFTER_DEFINING_SCAN.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    scanned_tx.send(()).expect("signal defining scan completed");
                    committed_rx
                        .recv_timeout(HANDOFF_DEADLINE)
                        .expect("source write committed before generation capture");
                }));
            });
            execute(refresher, &session, REFRESH);
        });
        scanned_rx
            .recv_timeout(HANDOFF_DEADLINE)
            .expect("refresh reached generation capture");
        execute(&cassie, &writer, CONCURRENT_INSERT);
        committed_tx.send(()).expect("release generation capture");
        handle.join().expect("refresh succeeds");
    });
    let rows = execute(&cassie, &writer, BASE_QUERY);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(10)], vec![Value::Int64(20)]]);
}

#[test]
fn should_keep_the_retained_base_row_visible_after_projection_activation() {
    // Arrange
    let (cassie, publisher) = fixture();
    let reader = cassie.create_session("reader", None);
    execute(
        &cassie,
        &reader,
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
    );
    execute(&cassie, &reader, BASE_QUERY);

    // Act
    execute(
        &cassie,
        &publisher,
        "ALTER MATERIALIZED PROJECTION freshness_projection BUILD VERSION",
    );
    execute(
        &cassie,
        &publisher,
        "ALTER MATERIALIZED PROJECTION freshness_projection ACTIVATE VERSION v2",
    );
    let rows = execute(
        &cassie,
        &reader,
        "SELECT amount FROM freshness_source WHERE amount >= 10 ORDER BY amount",
    );
    execute(&cassie, &reader, "ROLLBACK");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(10)]]);
}

#[test]
fn should_fall_back_when_the_selected_projection_version_has_older_source_rows() {
    // Arrange
    let (cassie, session) = fixture();
    execute(
        &cassie,
        &session,
        "ALTER MATERIALIZED PROJECTION freshness_projection BUILD VERSION",
    );
    execute(&cassie, &session, CONCURRENT_INSERT);
    execute(&cassie, &session, REFRESH);

    // Act
    execute(
        &cassie,
        &session,
        "ALTER MATERIALIZED PROJECTION freshness_projection ACTIVATE VERSION v2",
    );
    let rows = execute(&cassie, &session, BASE_QUERY);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(10)], vec![Value::Int64(20)]]);
}

#[test]
fn should_fall_back_when_a_replacement_source_reuses_the_old_generation() {
    // Arrange
    let (cassie, session) = fixture();
    execute(
        &cassie,
        &session,
        "ALTER MATERIALIZED PROJECTION freshness_projection BUILD VERSION",
    );
    let original = cassie
        .midge
        .row_schema("freshness_source")
        .expect("original source schema");
    let original_generation = cassie
        .midge
        .collection_generation("freshness_source")
        .expect("original source generation");
    execute(&cassie, &session, "DROP TABLE freshness_source");
    execute(
        &cassie,
        &session,
        "CREATE TABLE freshness_source (amount INT)",
    );
    execute(&cassie, &session, CONCURRENT_INSERT);
    assert_ne!(
        cassie
            .midge
            .row_schema("freshness_source")
            .unwrap()
            .relation_id,
        original.relation_id
    );
    assert_eq!(
        cassie
            .midge
            .collection_generation("freshness_source")
            .unwrap(),
        original_generation
    );

    // Act
    execute(
        &cassie,
        &session,
        "ALTER MATERIALIZED PROJECTION freshness_projection ACTIVATE VERSION v2",
    );
    let rows = execute(&cassie, &session, BASE_QUERY);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(20)]]);
}

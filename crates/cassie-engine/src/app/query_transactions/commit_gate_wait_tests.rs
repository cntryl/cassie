//! A writer that waits for a table write gate ends at its deadline (#2857).

use super::commit_catalog_wait_tests::commit_behind;
use super::*;
use crate::config::CassieRuntimeConfig;
use crate::midge::adapter::PublicationControlScope;
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use std::time::{Duration, Instant};

/// A database in which `waited` refers to `parent` when `referential` is set.
fn fixture(referential: bool) -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let session = cassie.create_session("writer", None);
    let reference = if referential {
        "REFERENCES parent (id)"
    } else {
        ""
    };
    for sql in [
        "CREATE TABLE parent (id INT PRIMARY KEY)",
        "INSERT INTO parent VALUES (1)",
        &format!("CREATE TABLE waited (id INT PRIMARY KEY, n INT {reference})"),
    ] {
        execute(&cassie, &session, sql);
    }
    (cassie, session)
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, Vec::new())
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

/// Refs #2857.
#[test]
fn should_cancel_a_read_committed_commit_behind_a_held_write_gate() {
    for referential in [false, true] {
        // Arrange
        let (cassie, writer) = fixture(referential);
        execute(&cassie, &writer, "BEGIN");
        execute(&cassie, &writer, "INSERT INTO waited VALUES (1, 1)");
        let gate = cassie
            .midge
            .collection_write_gate(&cassie.midge.canonical_collection_name("waited"));

        // Act
        let result = commit_behind(&cassie, &writer, gate.lock());

        // Assert
        let error = result.expect_err("another writer still holds the gate");
        assert_eq!(error.sql_state(), "57014");
        assert_eq!(writer.transaction_status(), "idle");
        let other = cassie.create_session("other", None);
        for session in [&other, &writer] {
            let rows = execute(&cassie, session, "SELECT id FROM waited");
            assert!(rows.is_empty(), "nothing is published: {rows:?}");
        }
        assert!(cassie.catalog_publication.try_write().is_some());
        execute(&cassie, &other, "INSERT INTO waited VALUES (1, 1)");
        execute(&cassie, &writer, "INSERT INTO waited VALUES (2, 1)");
        assert_eq!(
            execute(&cassie, &writer, "SELECT count(*) FROM waited"),
            [[Value::Int64(2)]]
        );
    }
}

/// Refs #2857.
#[test]
fn should_end_a_document_write_behind_a_held_write_gate_at_its_deadline() {
    // Arrange
    let (cassie, session) = fixture(false);
    let collection = cassie.midge.canonical_collection_name("waited");
    let gate = cassie.midge.collection_write_gate(&collection);
    let held = gate.lock();
    let (finished, outcome) = std::sync::mpsc::channel();
    let writing = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        let _request = PublicationControlScope::enter_for_rest(
            &QueryCancellationHandle::new(),
            Instant::now() + Duration::from_millis(20),
        );
        let result = writing.ingest_document(&collection, serde_json::json!({"id": 1, "n": 1}));
        finished.send(result).expect("report the write");
    });
    let result = outcome.recv_timeout(Duration::from_secs(10));
    drop(held);
    worker.join().expect("document worker");

    // Assert
    let error = result
        .expect("the wait ends at the deadline")
        .expect_err("another writer still holds the gate");
    assert!(
        matches!(error, CassieError::RestDeadlineExceeded),
        "{error}"
    );
    assert!(execute(&cassie, &session, "SELECT id FROM waited").is_empty());
}

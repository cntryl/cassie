//! COMMIT of staged rows waits for a schema change that is publishing (#2011).

use super::*;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::{Duration, Instant};

const COUNT: &str = "SELECT n FROM waited WHERE id = 1";

/// A transaction that has staged a row and is ready to commit.
fn open_writer() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let writer = cassie.create_session("writer", None);
    for sql in [
        "CREATE TABLE waited (id INT PRIMARY KEY, n INT)",
        "INSERT INTO waited VALUES (1, 0)",
        "BEGIN",
        "UPDATE waited SET n = 5 WHERE id = 1",
    ] {
        cassie
            .execute_sql(&writer, sql, Vec::new())
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    (cassie, writer)
}

/// Commits with a short deadline while this thread keeps `held`.
pub(super) fn commit_behind<G>(
    cassie: &Cassie,
    writer: &CassieSession,
    held: G,
) -> Result<(), CassieError> {
    let limits = CassieRuntimeLimits {
        query_timeout_ms: 20,
        ..CassieRuntimeLimits::default()
    };
    let (finished, outcome) = std::sync::mpsc::channel();
    let committer = cassie.clone();
    let committing = writer.clone();
    let worker = std::thread::spawn(move || {
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let result = committer.commit_transaction_with_controls(&committing, &controls);
        finished.send(result).expect("report the commit");
    });
    let result = outcome.recv_timeout(Duration::from_secs(10));
    drop(held);
    worker.join().expect("commit worker");
    result.expect("the wait ends at the deadline")
}

#[test]
fn should_release_everything_when_a_commit_times_out_behind_a_schema_change() {
    // Arrange
    let (cassie, writer) = open_writer();

    // Act
    let result = commit_behind(&cassie, &writer, cassie.catalog_publication.write());

    // Assert
    let error = result.expect_err("the schema change still holds the catalog");
    assert_eq!(error.sql_state(), "57014");
    assert_eq!(writer.transaction_status(), "idle");
    assert!(cassie.catalog_publication.try_write().is_some());
    let other = cassie.create_session("other", None);
    let rows = |sql: &str| {
        cassie
            .execute_sql(&other, sql, Vec::new())
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    };
    assert_eq!(rows(COUNT), [[Value::Int64(0)]]);
    rows("UPDATE waited SET n = 7 WHERE id = 1");
    assert_eq!(rows(COUNT), [[Value::Int64(7)]]);
}

#[test]
fn should_wait_for_an_alter_table_that_publishes_as_it_runs() {
    // Arrange
    let (cassie, writer) = open_writer();
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let alteration = cassie.table_alteration.alter(&controls);

    // Act
    let result = commit_behind(&cassie, &writer, alteration.expect("no COMMIT is running"));

    // Assert
    let error = result.expect_err("the table is still being altered");
    assert_eq!(error.sql_state(), "57014");
    assert_eq!(writer.transaction_status(), "idle");
    assert!(cassie.catalog_publication.try_write().is_some());
    assert!(cassie.table_alteration.alter(&controls).is_ok());
}

/// Refs #1864
#[test]
fn should_commit_a_read_at_once_while_a_schema_change_publishes() {
    // Arrange
    let (cassie, _writer) = open_writer();
    let reader = cassie.create_session("reader", None);
    let begin = || {
        reader
            .begin_implicit_transaction_for_operation(None)
            .expect("implicit transaction");
    };
    begin();
    cassie
        .execute_sql(&reader, COUNT, Vec::new())
        .expect("read in the implicit transaction");
    let immediate = reader.implicit_commit_is_immediate();

    // Act
    let result = commit_behind(&cassie, &reader, cassie.catalog_publication.write());

    // Assert
    assert!(immediate);
    result.expect("a read has nothing to wait for");
    assert_eq!(reader.transaction_status(), "idle");
    begin();
    cassie
        .execute_sql(&reader, "INSERT INTO waited VALUES (2, 0)", Vec::new())
        .expect("staged row");
    assert!(!reader.implicit_commit_is_immediate());
}

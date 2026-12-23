//! COMMIT of staged rows waits for a schema change that is publishing (#2011).

use super::*;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::{Duration, Instant};

const COUNT: &str = "SELECT n FROM waited WHERE id = 1";

#[test]
fn should_release_everything_when_a_commit_times_out_behind_a_schema_change() {
    // Arrange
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
    let limits = CassieRuntimeLimits {
        query_timeout_ms: 20,
        ..CassieRuntimeLimits::default()
    };
    let (finished, outcome) = std::sync::mpsc::channel();
    let committer = cassie.clone();
    let committing = writer.clone();
    let publication = cassie.catalog_publication.write();

    // Act
    let worker = std::thread::spawn(move || {
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let result = committer.commit_transaction_with_controls(&committing, &controls);
        finished.send(result).expect("report the commit");
    });
    let result = outcome.recv_timeout(Duration::from_secs(10));
    drop(publication);
    worker.join().expect("commit worker");

    // Assert
    let error = result
        .expect("the wait ends at the deadline")
        .expect_err("the schema change still holds the catalog");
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

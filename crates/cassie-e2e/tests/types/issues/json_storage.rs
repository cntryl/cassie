//! `JSON` and `JSONB` values across a restart, from an older stored form and
//! from an event replay.

use crate::support_sql::{canonical_test_collection, new_in_memory_cassie, new_local_cassie};
use cassie::app::{Cassie, ProjectionReplayBatch, ProjectionReplayEvent};
use cassie::types::Value;
use serde_json::json;

struct Directory(String);

impl Drop for Directory {
    fn drop(&mut self) {
        let removed = std::fs::remove_dir_all(&self.0);
        assert!(
            removed.is_ok() || std::thread::panicking(),
            "unable to remove {}",
            self.0
        );
    }
}

fn run(cassie: &Cassie, sql: &str) -> Vec<Vec<Value>> {
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

/// Refs #2305.
#[test]
fn should_return_the_written_text_of_a_json_column_after_a_restart() {
    // Arrange
    let directory = Directory(crate::support_sql::data_dir("json-text-restart"));
    let written = r#"{"b":  1, "a": 2}"#;
    {
        let cassie = new_local_cassie(&directory.0).expect("open local storage");
        cassie.startup().expect("startup");
        run(&cassie, "CREATE TABLE t (id INT PRIMARY KEY, j JSON)");
        run(&cassie, &format!("INSERT INTO t VALUES (1, '{written}')"));
        cassie.shutdown();
    }
    let cassie = new_local_cassie(&directory.0).expect("reopen local storage");
    cassie.startup().expect("restart");

    // Act
    let rows = run(&cassie, "SELECT CAST(j AS TEXT) FROM t");
    cassie.shutdown();

    // Assert
    assert_eq!(rows, vec![vec![Value::String(written.to_owned())]]);
}

/// The stored form of an older version is the parsed document.
///
/// Refs #2305.
#[test]
fn should_read_a_json_value_that_an_older_version_stored() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("in-memory fixture");
    cassie.startup().expect("startup");
    run(&cassie, "CREATE TABLE t (id INT PRIMARY KEY, j JSON)");
    cassie
        .midge
        .put_document(
            &canonical_test_collection(&cassie, "t"),
            Some("old".to_owned()),
            json!({"id": 1, "j": {"b": 1, "a": 2}}),
        )
        .expect("store the old row");

    // Act
    let rows = run(&cassie, "SELECT j->>'a', j->>'b' FROM t");

    // Assert
    assert_eq!(
        rows,
        vec![vec![
            Value::String("2".to_owned()),
            Value::String("1".to_owned())
        ]]
    );
}

/// Refs #2614.
#[test]
fn should_store_sql_null_from_a_default_null_in_an_event_replay() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("in-memory fixture");
    cassie.startup().expect("startup");
    run(
        &cassie,
        "CREATE TABLE r (id INT PRIMARY KEY, b JSONB DEFAULT NULL, js JSON DEFAULT NULL)",
    );
    let batch = ProjectionReplayBatch {
        projection: canonical_test_collection(&cassie, "r"),
        source_identity: "defaults-stream".to_owned(),
        batch_id: "batch-1".to_owned(),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: "event-1".to_owned(),
            checkpoint: "checkpoint-1".to_owned(),
            position: None,
            document_id: "row-1".to_owned(),
            payload: Some(json!({"id": 1})),
        }],
    };

    // Act
    let applied = cassie
        .replay_projection_batch(batch)
        .map(|report| report.applied_event_count)
        .map_err(|error| error.to_string());

    // Assert
    assert_eq!(applied, Ok(1));
    assert_eq!(
        run(&cassie, "SELECT b IS NULL, js IS NULL FROM r"),
        vec![vec![Value::Bool(true), Value::Bool(true)]]
    );
}

fn replayed(cassie: &Cassie, table: &str, events: &[(&str, Option<serde_json::Value>)]) -> u64 {
    let events = events
        .iter()
        .enumerate()
        .map(|(index, (row, payload))| ProjectionReplayEvent {
            event_id: format!("event-{index}"),
            checkpoint: format!("checkpoint-{index}"),
            position: None,
            document_id: (*row).to_owned(),
            payload: payload.clone(),
        });
    let batch = ProjectionReplayBatch {
        projection: canonical_test_collection(cassie, table),
        source_identity: "issues-stream".to_owned(),
        batch_id: "batch-1".to_owned(),
        lag: 0,
        events: events.collect(),
    };
    cassie
        .replay_projection_batch(batch)
        .unwrap_or_else(|error| panic!("replay {table}: {error}"))
        .applied_event_count
}

/// Refs #2185.
#[test]
fn should_replay_an_event_with_nan_and_infinity_in_float_arrays() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("in-memory fixture");
    cassie.startup().expect("startup");
    run(
        &cassie,
        "CREATE TABLE f (id INT PRIMARY KEY, a FLOAT[], r REAL[])",
    );
    let payload = json!({"id": 1, "a": ["NaN", "Infinity", 1], "r": ["-Infinity", "NaN"]});

    // Act
    let applied = replayed(&cassie, "f", &[("row-1", Some(payload))]);

    // Assert
    assert_eq!(applied, 1);
    assert_eq!(
        run(&cassie, "SELECT a::text, r::text FROM f"),
        [["{NaN,Infinity,1}", "{-Infinity,NaN}"].map(|text| Value::String(text.to_owned()))]
    );
}

/// Refs #2407. A replay runs no foreign key actions: it refuses to orphan a row,
/// whatever the columns are called.
#[test]
fn should_not_orphan_a_row_that_a_quoted_column_refers_from_in_an_event_replay() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("in-memory fixture");
    cassie.startup().expect("startup");
    for sql in [
        r#"CREATE TABLE parents ("Id" INT PRIMARY KEY)"#,
        r#"CREATE TABLE children (n INT, "Parent.Id" INT REFERENCES parents("Id") ON DELETE CASCADE)"#,
        r#"CREATE TABLE notes (n INT, "Parent Id" INT REFERENCES parents("Id") ON DELETE SET NULL)"#,
    ] {
        run(&cassie, sql);
    }
    let stored = replayed(
        &cassie,
        "parents",
        &[
            ("row-1", Some(json!({"Id": 1}))),
            ("row-2", Some(json!({"Id": 2}))),
        ],
    );
    run(&cassie, "INSERT INTO children VALUES (1, 1), (2, 2)");
    run(&cassie, "INSERT INTO notes VALUES (1, 1)");
    let batch = ProjectionReplayBatch {
        projection: canonical_test_collection(&cassie, "parents"),
        source_identity: "issues-stream".to_owned(),
        batch_id: "batch-2".to_owned(),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: "event-delete".to_owned(),
            checkpoint: "checkpoint-delete".to_owned(),
            position: None,
            document_id: "row-1".to_owned(),
            payload: None,
        }],
    };

    // Act
    let applied = cassie
        .replay_projection_batch(batch)
        .map(|report| report.applied_event_count)
        .map_err(|error| error.to_string());

    // Assert
    let refusal = applied.expect_err("the row is referenced");
    assert!(refusal.contains("Parent"), "{refusal}");
    assert_eq!(stored, 2);
    assert_eq!(
        run(&cassie, r#"SELECT "Id" FROM parents ORDER BY 1"#),
        [[Value::Int64(1)], [Value::Int64(2)]]
    );
}

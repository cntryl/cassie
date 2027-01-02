//! Writes outside a SQL statement, which are REST document deletes and projection
//! replay, beside an open READ COMMITTED transaction that updated the row.

use super::*;
use crate::app::publication_hooks::{at_next_publication, PublicationPoint};
use crate::app::{ProjectionReplayBatch, ProjectionReplayEvent};

/// A projection whose replayed row `doc-1` has an uncommitted `a = 10`.
fn updated_projection() -> (Fixture, String) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let rc = cassie.create_session("rc", None);
    let rr = cassie.create_session("rr", None);
    let fixture = Fixture { cassie, rc, rr };
    fixture.run(&fixture.rc, "CREATE TABLE p (a INT, b INT)");
    let projection = fixture.cassie.midge.canonical_collection_name("p");
    fixture
        .cassie
        .replay_projection_batch(replay_batch(&projection, 1, "doc-1", 0))
        .expect("first event");
    fixture.run(&fixture.rc, "BEGIN");
    fixture.run(&fixture.rc, "UPDATE p SET a = 10");
    (fixture, projection)
}

/// One event that stores `a = 0` and `b` in row `document_id`.
fn replay_batch(
    projection: &str,
    position: u64,
    document_id: &str,
    b: i64,
) -> ProjectionReplayBatch {
    ProjectionReplayBatch {
        projection: projection.to_owned(),
        source_identity: "orders".to_owned(),
        batch_id: format!("batch-{position}"),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: format!("event-{position}"),
            checkpoint: format!("checkpoint-{position}"),
            position: Some(position),
            document_id: document_id.to_owned(),
            payload: Some(serde_json::json!({"a": 0, "b": b})),
        }],
    }
}

fn delete_document(cassie: &Cassie, projection: &str) -> Result<(), CassieError> {
    cassie
        .delete_document_with_referential_actions(
            projection,
            "doc-1",
            &QueryCancellationHandle::new(),
        )
        .map(|_| ())
}

fn replay_update(cassie: &Cassie, projection: &str) -> Result<(), CassieError> {
    cassie
        .replay_projection_batch(replay_batch(projection, 2, "doc-1", 20))
        .map(|_| ())
}

fn stored_rows(fixture: &Fixture) -> Vec<Vec<Value>> {
    fixture
        .run(&fixture.rr, "SELECT a, b FROM p ORDER BY a, b")
        .rows()
        .to_vec()
}

fn values(a: i64, b: i64) -> Vec<Value> {
    vec![Value::Int64(a), Value::Int64(b)]
}

/// Runs `write` beside the open update, which then ends with `end`.
fn write_beside_the_update(
    end: &str,
    write: impl FnOnce(&Cassie, &str) -> Result<(), CassieError> + Send,
) -> Outcome {
    let (fixture, projection) = updated_projection();
    let (waited, second) = fixture.beside(
        || write(&fixture.cassie, &projection).map_err(|error| error.descriptor().sql_state),
        |waited| {
            if waited {
                fixture.run(&fixture.rc, end);
            }
        },
    );
    if !waited {
        fixture.run(&fixture.rc, end);
    }
    assert!(!fixture.cassie.transaction_unique_waits.has_row_owners());
    Outcome {
        waited,
        second,
        row: stored_rows(&fixture),
    }
}

/// Cancels `write` while it waits for the open update, which then commits.
fn cancel_beside_the_update(
    fixture: &Fixture,
    write: impl FnOnce(&QueryCancellationHandle) -> Result<(), CassieError> + Send,
) -> Outcome {
    let cancellation = QueryCancellationHandle::new();
    let (waited, second) = fixture.beside(
        || write(&cancellation).map_err(|error| error.descriptor().sql_state),
        |_| {
            cancellation.cancel();
        },
    );
    fixture.run(&fixture.rc, "COMMIT");
    Outcome {
        waited,
        second,
        row: stored_rows(fixture),
    }
}

#[test]
fn should_delete_a_document_after_the_open_update_commits() {
    // Arrange
    let write = delete_document;

    // Act
    let outcome = write_beside_the_update("COMMIT", write);

    // Assert
    assert_eq!(outcome, waited(Ok(()), Vec::new()));
}

#[test]
fn should_delete_a_document_after_the_open_update_rolls_back() {
    // Arrange
    let write = delete_document;

    // Act
    let outcome = write_beside_the_update("ROLLBACK", write);

    // Assert
    assert_eq!(outcome, waited(Ok(()), Vec::new()));
}

/// Refs #2886.
#[test]
fn should_keep_every_row_when_a_document_delete_is_canceled_after_its_actions() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p(id) ON DELETE CASCADE)",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (10, 1), (11, 1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let parents = cassie.midge.canonical_collection_name("p");
    let parent = cassie.midge.scan_documents(&parents).expect("parents")[0]
        .id
        .clone();
    let cancellation = QueryCancellationHandle::new();
    let cancel = cancellation.clone();
    at_next_publication(&cassie, PublicationPoint::Before, move |_| {
        cancel.cancel();
    });

    // Act
    let deleted = cassie.delete_document_with_referential_actions(&parents, &parent, &cancellation);

    // Assert
    assert_eq!(
        deleted.map_err(|error| error.descriptor().sql_state),
        Err("57014")
    );
    let count = |sql: &str| {
        let result = cassie.execute_sql(&session, sql, vec![]).expect(sql);
        result.rows().len()
    };
    assert_eq!(
        (count("SELECT id FROM p"), count("SELECT id FROM c")),
        (1, 2)
    );
}

#[test]
fn should_replay_an_event_after_the_open_update_commits() {
    // Arrange
    let write = replay_update;

    // Act
    let outcome = write_beside_the_update("COMMIT", write);

    // Assert
    assert_eq!(outcome, waited(Ok(()), vec![values(0, 20)]));
}

#[test]
fn should_replay_an_event_after_the_open_update_rolls_back() {
    // Arrange
    let write = replay_update;

    // Act
    let outcome = write_beside_the_update("ROLLBACK", write);

    // Assert
    assert_eq!(outcome, waited(Ok(()), vec![values(0, 20)]));
}

#[test]
fn should_replay_another_row_beside_the_open_update() {
    // Arrange
    let write = |cassie: &Cassie, projection: &str| {
        cassie
            .replay_projection_batch(replay_batch(projection, 2, "doc-2", 20))
            .map(|_| ())
    };

    // Act
    let outcome = write_beside_the_update("COMMIT", write);

    // Assert
    let expected = Outcome {
        waited: false,
        second: Ok(()),
        row: vec![values(0, 20), values(10, 0)],
    };
    assert_eq!(outcome, expected);
}

#[test]
fn should_leave_no_claim_when_the_row_wait_of_a_document_delete_is_canceled() {
    // Arrange
    let (fixture, projection) = updated_projection();
    let cassie = &fixture.cassie;

    // Act
    let outcome = cancel_beside_the_update(&fixture, |cancellation| {
        cassie
            .delete_document_with_referential_actions(&projection, "doc-1", cancellation)
            .map(|_| ())
    });

    // Assert
    assert_eq!(outcome, waited(Err("57014"), vec![values(10, 0)]));
    assert_eq!(fixture.waiting(), 0);
    assert!(!cassie.transaction_unique_waits.has_row_owners());
}

#[test]
fn should_keep_a_replay_batch_retryable_when_its_row_wait_is_canceled() {
    // Arrange
    let (fixture, projection) = updated_projection();
    let cassie = &fixture.cassie;

    // Act
    let outcome = cancel_beside_the_update(&fixture, |cancellation| {
        cassie
            .replay_projection_batch_cancellable(
                replay_batch(&projection, 2, "doc-1", 20),
                cancellation,
            )
            .map(|_| ())
    });
    let waiting = fixture.waiting();
    let owned = cassie.transaction_unique_waits.has_row_owners();
    let metadata = cassie
        .midge
        .projection_metadata(&projection)
        .expect("projection metadata")
        .expect("replayed projection");
    let retried = replay_update(cassie, &projection);

    // Assert
    assert_eq!(outcome, waited(Err("57014"), vec![values(10, 0)]));
    assert_eq!((waiting, owned), (0, false));
    assert_eq!(metadata.source_checkpoint.as_deref(), Some("checkpoint-1"));
    assert_eq!(metadata.last_error, None);
    assert!(retried.is_ok());
    assert_eq!(stored_rows(&fixture), vec![values(0, 20)]);
}

#[test]
fn should_replay_rows_that_an_open_transaction_updates_in_the_opposite_order() {
    // Arrange
    let (fixture, projection) = updated_projection();
    let Fixture { cassie, rc, .. } = &fixture;
    cassie
        .replay_projection_batch(replay_batch(&projection, 2, "doc-2", 2))
        .expect("second row");
    let mut batch = replay_batch(&projection, 3, "doc-2", 20);
    batch
        .events
        .extend(replay_batch(&projection, 4, "doc-1", 30).events);
    let mut owner = (Ok(()), Ok(()));

    // Act
    let (waited, replayed) = fixture.beside(
        || cassie.replay_projection_batch(batch).map(|_| ()),
        |_| {
            let updated = fixture.write(rc, "UPDATE p SET a = 11 WHERE b = 2");
            owner = (updated, fixture.write(rc, "COMMIT"));
        },
    );

    // Assert
    assert!(waited);
    assert_eq!(owner, (Ok(()), Ok(())));
    assert!(replayed.is_ok());
    assert!(!cassie.transaction_unique_waits.has_row_owners());
    assert_eq!(stored_rows(&fixture), vec![values(0, 20), values(0, 30)]);
}

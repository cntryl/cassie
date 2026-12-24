//! The replay ledger and checkpoint of a table belong to its rows (#2030).

use cassie::app::{
    Cassie, CassieSession, ProjectionReplayBatch, ProjectionReplayEvent, ProjectionReplayReport,
};
use cassie::types::Value;
use cassie_runtime::CassieError;

use super::support_sql::{canonical_test_collection, new_in_memory_cassie};

const SOURCE: &str = "orders-stream";

fn with_cassie(test: impl FnOnce(&Cassie, &CassieSession)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        test(&cassie, &session);
    });
}

fn execute(cassie: &Cassie, session: &CassieSession, statements: &[&str]) {
    for statement in statements {
        cassie
            .execute_sql(session, statement, vec![])
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
}

fn create_table(cassie: &Cassie, session: &CassieSession, table: &str) {
    execute(
        cassie,
        session,
        &[&format!("CREATE TABLE {table} (title TEXT)")],
    );
}

/// Event `number` puts its own document at that position of the source.
fn event(number: u64) -> ProjectionReplayEvent {
    ProjectionReplayEvent {
        event_id: format!("event-{number}"),
        checkpoint: format!("checkpoint-{number}"),
        position: Some(number),
        document_id: format!("document-{number}"),
        payload: Some(serde_json::json!({ "title": format!("title-{number}") })),
    }
}

fn try_replay(
    cassie: &Cassie,
    table: &str,
    events: Vec<ProjectionReplayEvent>,
) -> Result<ProjectionReplayReport, CassieError> {
    cassie.replay_projection_batch(ProjectionReplayBatch {
        projection: canonical_test_collection(cassie, table),
        source_identity: SOURCE.to_string(),
        batch_id: "batch".to_string(),
        lag: 0,
        events,
    })
}

/// Replays `numbers` into `table` and returns how many applied and skipped.
fn replay(cassie: &Cassie, table: &str, numbers: &[u64]) -> (u64, u64) {
    let events = numbers.iter().copied().map(event).collect();
    let report = try_replay(cassie, table, events).expect("replay");
    (report.applied_event_count, report.skipped_duplicate_count)
}

fn row_count(cassie: &Cassie, session: &CassieSession, table: &str) -> Value {
    cassie
        .execute_sql(session, &format!("SELECT count(*) FROM {table}"), vec![])
        .expect("count")
        .rows()[0][0]
        .clone()
}

/// Source identity, checkpoint, position and last event of `table`.
fn checkpoint(cassie: &Cassie, session: &CassieSession, table: &str) -> Vec<Value> {
    let projection = canonical_test_collection(cassie, table);
    cassie
        .execute_sql(
            session,
            &format!(
                "SELECT source_identity, source_checkpoint, source_position, \
                 last_applied_event_id FROM pg_catalog.pg_projection_checkpoints \
                 WHERE collection = '{projection}'"
            ),
            vec![],
        )
        .expect("checkpoint")
        .rows()[0]
        .clone()
}

fn checkpoint_at(number: u64) -> Vec<Value> {
    vec![
        Value::String(SOURCE.to_string()),
        Value::String(format!("checkpoint-{number}")),
        Value::Int64(i64::try_from(number).expect("position")),
        Value::String(format!("event-{number}")),
    ]
}

fn no_checkpoint() -> Vec<Value> {
    vec![
        Value::String(String::new()),
        Value::String(String::new()),
        Value::Int64(0),
        Value::String(String::new()),
    ]
}

#[test]
fn should_apply_every_event_again_after_truncate() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "truncated_orders");
        replay(cassie, "truncated_orders", &[1, 2]);
        execute(cassie, session, &["TRUNCATE truncated_orders"]);

        // Act
        let replayed = replay(cassie, "truncated_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (2, 0));
        assert_eq!(
            row_count(cassie, session, "truncated_orders"),
            Value::Int64(2)
        );
    });
}

#[test]
fn should_clear_the_checkpoint_of_a_truncated_table() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "cleared_orders");
        replay(cassie, "cleared_orders", &[1, 2]);

        // Act
        execute(cassie, session, &["TRUNCATE cleared_orders"]);

        // Assert
        assert_eq!(
            checkpoint(cassie, session, "cleared_orders"),
            no_checkpoint()
        );
    });
}

#[test]
fn should_apply_every_event_to_a_recreated_table() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "recreated_orders");
        replay(cassie, "recreated_orders", &[1, 2]);
        execute(cassie, session, &["DROP TABLE recreated_orders"]);
        create_table(cassie, session, "recreated_orders");

        // Act
        let before = checkpoint(cassie, session, "recreated_orders");
        let replayed = replay(cassie, "recreated_orders", &[1, 2]);

        // Assert
        assert_eq!(before, no_checkpoint());
        assert_eq!(replayed, (2, 0));
        assert_eq!(
            row_count(cassie, session, "recreated_orders"),
            Value::Int64(2)
        );
    });
}

#[test]
fn should_start_a_table_recreated_in_one_transaction_with_an_empty_ledger() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "replaced_orders");
        replay(cassie, "replaced_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "DROP TABLE replaced_orders",
                "CREATE TABLE replaced_orders (title TEXT)",
                "COMMIT",
            ],
        );

        // Act
        let replayed = replay(cassie, "replaced_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (2, 0));
    });
}

#[test]
fn should_let_each_table_keep_its_events_after_a_rename_swap() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "live_orders");
        create_table(cassie, session, "staging_orders");
        replay(cassie, "live_orders", &[1]);
        replay(cassie, "staging_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "ALTER TABLE live_orders RENAME TO retired_orders",
                "ALTER TABLE staging_orders RENAME TO live_orders",
            ],
        );

        // Act
        let live_checkpoint = checkpoint(cassie, session, "live_orders");
        let retired_checkpoint = checkpoint(cassie, session, "retired_orders");
        let live = replay(cassie, "live_orders", &[1, 2, 3]);
        let retired = replay(cassie, "retired_orders", &[1, 2]);

        // Assert
        assert_eq!(live_checkpoint, checkpoint_at(2));
        assert_eq!(retired_checkpoint, checkpoint_at(1));
        assert_eq!(live, (1, 2));
        assert_eq!(retired, (1, 1));
    });
}

#[test]
fn should_let_each_table_keep_its_events_after_a_swap_in_one_transaction() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "current_orders");
        create_table(cassie, session, "rebuilt_orders");
        replay(cassie, "current_orders", &[1]);
        replay(cassie, "rebuilt_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "ALTER TABLE current_orders RENAME TO previous_orders",
                "ALTER TABLE rebuilt_orders RENAME TO current_orders",
                "COMMIT",
            ],
        );

        // Act
        let current = replay(cassie, "current_orders", &[1, 2, 3]);
        let previous = replay(cassie, "previous_orders", &[1, 2]);

        // Assert
        assert_eq!(current, (1, 2));
        assert_eq!(previous, (1, 1));
    });
}

#[test]
fn should_start_a_table_empty_after_a_renamed_table_is_dropped_in_one_transaction() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "renamed_orders");
        replay(cassie, "renamed_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "ALTER TABLE renamed_orders RENAME TO held_orders",
                "DROP TABLE held_orders",
                "CREATE TABLE held_orders (title TEXT)",
                "COMMIT",
            ],
        );

        // Act
        let replayed = replay(cassie, "held_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (2, 0));
    });
}

#[test]
fn should_drop_the_events_of_the_old_table_of_a_swap_in_one_transaction() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "served_orders");
        create_table(cassie, session, "rebuilt_orders");
        replay(cassie, "served_orders", &[1, 2]);
        replay(cassie, "rebuilt_orders", &[3]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "ALTER TABLE served_orders RENAME TO retired_orders",
                "ALTER TABLE rebuilt_orders RENAME TO served_orders",
                "DROP TABLE retired_orders",
                "CREATE TABLE retired_orders (title TEXT)",
                "COMMIT",
            ],
        );

        // Act
        let retired = replay(cassie, "retired_orders", &[1, 2]);
        let served = replay(cassie, "served_orders", &[3]);

        // Assert
        assert_eq!((retired, served), ((2, 0), (0, 1)));
    });
}

#[test]
fn should_keep_the_events_of_a_table_whose_schema_is_renamed() {
    // Arrange
    with_cassie(|cassie, session| {
        execute(cassie, session, &["CREATE SCHEMA replay_before"]);
        create_table(cassie, session, "replay_before.orders");
        replay(cassie, "replay_before.orders", &[1, 2]);
        execute(
            cassie,
            session,
            &["ALTER SCHEMA replay_before RENAME TO replay_after"],
        );

        // Act
        let replayed = replay(cassie, "replay_after.orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (0, 2));
    });
}

#[test]
fn should_clear_the_events_of_a_table_truncated_after_its_rename() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "moving_orders");
        replay(cassie, "moving_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "ALTER TABLE moving_orders RENAME TO moved_orders",
                "TRUNCATE moved_orders",
                "COMMIT",
            ],
        );

        // Act
        let replayed = replay(cassie, "moved_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (2, 0));
    });
}

#[test]
fn should_apply_every_event_again_after_a_committed_truncate_transaction() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "committed_orders");
        replay(cassie, "committed_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &["BEGIN", "TRUNCATE committed_orders", "COMMIT"],
        );

        // Act
        let replayed = replay(cassie, "committed_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (2, 0));
    });
}

#[test]
fn should_keep_the_events_after_a_rolled_back_truncate() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "kept_orders");
        replay(cassie, "kept_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &["BEGIN", "TRUNCATE kept_orders", "ROLLBACK"],
        );

        // Act
        let restored = checkpoint(cassie, session, "kept_orders");
        let replayed = replay(cassie, "kept_orders", &[1, 2]);

        // Assert
        assert_eq!(restored, checkpoint_at(2));
        assert_eq!(replayed, (0, 2));
    });
}

#[test]
fn should_keep_the_events_after_a_truncate_rolled_back_to_a_savepoint() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "savepoint_orders");
        replay(cassie, "savepoint_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "SAVEPOINT before_truncate",
                "TRUNCATE savepoint_orders",
                "ROLLBACK TO SAVEPOINT before_truncate",
                "COMMIT",
            ],
        );

        // Act
        let restored = checkpoint(cassie, session, "savepoint_orders");
        let replayed = replay(cassie, "savepoint_orders", &[1, 2]);

        // Assert
        assert_eq!(restored, checkpoint_at(2));
        assert_eq!(replayed, (0, 2));
    });
}

#[test]
fn should_keep_the_events_after_a_rolled_back_drop() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "undropped_orders");
        replay(cassie, "undropped_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &["BEGIN", "DROP TABLE undropped_orders", "ROLLBACK"],
        );

        // Act
        let replayed = replay(cassie, "undropped_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (0, 2));
    });
}

#[test]
fn should_keep_the_events_after_a_rolled_back_rename() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "unmoved_orders");
        replay(cassie, "unmoved_orders", &[1, 2]);
        execute(
            cassie,
            session,
            &[
                "BEGIN",
                "ALTER TABLE unmoved_orders RENAME TO elsewhere_orders",
                "ROLLBACK",
            ],
        );

        // Act
        let replayed = replay(cassie, "unmoved_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (0, 2));
    });
}

#[test]
fn should_keep_the_events_of_deleted_rows() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "deleted_orders");
        replay(cassie, "deleted_orders", &[1, 2]);
        execute(cassie, session, &["DELETE FROM deleted_orders"]);

        // Act
        let replayed = replay(cassie, "deleted_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (0, 2));
    });
}

#[test]
fn should_refuse_to_commit_a_truncate_after_a_replay_moved_the_checkpoint() {
    // Arrange
    with_cassie(|cassie, session| {
        create_table(cassie, session, "raced_orders");
        replay(cassie, "raced_orders", &[1]);
        execute(cassie, session, &["BEGIN", "TRUNCATE raced_orders"]);
        // Deleting a row that never existed records the event without moving
        // the table's write generation.
        let mut delete = event(2);
        delete.payload = None;
        try_replay(cassie, "raced_orders", vec![delete]).expect("replay");

        // Act
        let committed = cassie.execute_sql(session, "COMMIT", vec![]);

        // Assert
        assert!(committed.is_err());
        assert_eq!(replay(cassie, "raced_orders", &[1, 2]), (0, 2));
    });
}

#[test]
fn should_ignore_events_an_older_version_left_under_a_new_table_name() {
    // Arrange
    with_cassie(|cassie, session| {
        cassie
            .midge
            .record_projection_event("orphaned_orders", SOURCE, "event-1", "old-batch")
            .expect("leftover event");
        create_table(cassie, session, "orphaned_orders");

        // Act
        let replayed = replay(cassie, "orphaned_orders", &[1]);

        // Assert
        assert_eq!(replayed, (1, 0));
    });
}

#[test]
fn should_ignore_events_an_older_version_left_under_a_rename_target() {
    // Arrange
    with_cassie(|cassie, session| {
        cassie
            .midge
            .record_projection_event("adopted_orders", SOURCE, "event-2", "old-batch")
            .expect("leftover event");
        create_table(cassie, session, "adopting_orders");
        replay(cassie, "adopting_orders", &[1]);
        execute(
            cassie,
            session,
            &["ALTER TABLE adopting_orders RENAME TO adopted_orders"],
        );

        // Act
        let replayed = replay(cassie, "adopted_orders", &[1, 2]);

        // Assert
        assert_eq!(replayed, (1, 1));
    });
}

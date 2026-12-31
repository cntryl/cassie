use crate::app::{Cassie, ProjectionReplayBatch, ProjectionReplayEvent};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_storage::adapter::{observe_native_commits, NativeCommitObservation};

fn fixture() -> (Cassie, String) {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE replay_policy_docs (title TEXT)",
            vec![],
        )
        .unwrap();
    let projection = cassie.midge.canonical_collection_name("replay_policy_docs");
    (cassie, projection)
}

fn batch(projection: &str) -> ProjectionReplayBatch {
    ProjectionReplayBatch {
        projection: projection.to_owned(),
        source_identity: "stream".to_owned(),
        batch_id: "batch-1".to_owned(),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: "event-1".to_owned(),
            checkpoint: "checkpoint-1".to_owned(),
            position: Some(1),
            document_id: "doc-1".to_owned(),
            payload: Some(serde_json::json!({"title": "alpha"})),
        }],
    }
}

#[test]
fn should_reject_strict_replay_without_applying_rows_or_checkpoint() {
    // Arrange
    let (cassie, projection) = fixture();
    let before = cassie
        .midge
        .projection_metadata(&projection)
        .unwrap()
        .unwrap();

    // Act
    let result = cassie.replay_projection_batch_strict(batch(&projection));
    let after = cassie
        .midge
        .projection_metadata(&projection)
        .unwrap()
        .unwrap();
    let document = cassie.midge.get_document(&projection, "doc-1").unwrap();

    // Assert
    assert!(result.is_err());
    assert!(document.is_none());
    assert_eq!(after.source_checkpoint, before.source_checkpoint);
}

#[test]
fn should_use_buffered_wal_for_default_replay() {
    // Arrange
    let (cassie, projection) = fixture();

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.replay_projection_batch(batch(&projection)));

    // Assert
    assert_eq!(result.unwrap().applied_event_count, 1);
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts > 0);
    assert_eq!(writes.best_effort_attempts, 0);
    assert_eq!(
        cassie
            .midge
            .projection_metadata(&projection)
            .unwrap()
            .unwrap()
            .source_checkpoint
            .as_deref(),
        Some("checkpoint-1")
    );
}

#[test]
fn should_not_submit_a_strict_replay_commit() {
    // Arrange
    let (cassie, projection) = fixture();

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.replay_projection_batch_strict(batch(&projection)));

    // Assert
    assert!(result.is_err());
    assert_eq!(writes.attempted, 0);
    assert_eq!(writes.primary_buffered_attempts, 0);
    assert_eq!(writes.best_effort_attempts, 0);
    assert_eq!(
        cassie
            .midge
            .projection_metadata(&projection)
            .unwrap()
            .unwrap()
            .source_checkpoint
            .as_deref(),
        None
    );
}

#[test]
fn should_use_replayable_policy_for_metadata_only_batches() {
    // Arrange
    let (cassie, projection) = fixture();
    cassie.replay_projection_batch(batch(&projection)).unwrap();
    let mut empty = batch(&projection);
    empty.batch_id = "empty".to_owned();
    empty.events.clear();

    // Act
    let (empty_result, empty_writes) =
        observe_native_commits(|| cassie.replay_projection_batch(empty));
    let (duplicate_result, duplicate_writes) =
        observe_native_commits(|| cassie.replay_projection_batch(batch(&projection)));

    // Assert
    assert_eq!(empty_result.unwrap().applied_event_count, 0);
    assert_eq!(duplicate_result.unwrap().skipped_duplicate_count, 1);
    assert_eq!(empty_writes.first_policy, Some("local_buffered"));
    assert_eq!(duplicate_writes.first_policy, Some("local_buffered"));
    assert!(empty_writes.primary_buffered_attempts > 0);
    assert!(duplicate_writes.primary_buffered_attempts > 0);
    assert_eq!(empty_writes.best_effort_attempts, 0);
    assert_eq!(duplicate_writes.best_effort_attempts, 0);
}

#[test]
fn should_reject_strict_metadata_only_batches_without_writes() {
    // Arrange
    let (cassie, projection) = fixture();
    cassie.replay_projection_batch(batch(&projection)).unwrap();
    let mut empty = batch(&projection);
    empty.batch_id = "empty".to_owned();
    empty.events.clear();

    // Act
    let (empty_result, empty_writes) =
        observe_native_commits(|| cassie.replay_projection_batch_strict(empty));
    let (duplicate_result, duplicate_writes) =
        observe_native_commits(|| cassie.replay_projection_batch_strict(batch(&projection)));

    // Assert
    assert!(empty_result.is_err());
    assert!(duplicate_result.is_err());
    assert_eq!(empty_writes.attempted, 0);
    assert_eq!(duplicate_writes.attempted, 0);
}

fn delete_missing(projection: &str) -> ProjectionReplayBatch {
    let mut batch = batch(projection);
    "batch-2".clone_into(&mut batch.batch_id);
    "event-2".clone_into(&mut batch.events[0].event_id);
    "checkpoint-2".clone_into(&mut batch.events[0].checkpoint);
    batch.events[0].position = Some(2);
    "missing".clone_into(&mut batch.events[0].document_id);
    batch.events[0].payload = None;
    batch
}

#[test]
fn should_use_replayable_policy_for_missing_row_deletion() {
    // Arrange
    let (cassie, projection) = fixture();
    cassie.replay_projection_batch(batch(&projection)).unwrap();

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.replay_projection_batch(delete_missing(&projection)));

    // Assert
    assert_eq!(result.unwrap().applied_event_count, 1);
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert_eq!(writes.best_effort_attempts, 0);
    assert_eq!(
        cassie
            .midge
            .projection_metadata(&projection)
            .unwrap()
            .unwrap()
            .source_checkpoint
            .as_deref(),
        Some("checkpoint-2")
    );
}

#[test]
fn should_reject_strict_missing_row_deletion_without_advancing_checkpoint() {
    // Arrange
    let (cassie, projection) = fixture();
    cassie.replay_projection_batch(batch(&projection)).unwrap();

    // Act
    let (result, writes) = observe_native_commits(|| {
        cassie.replay_projection_batch_strict(delete_missing(&projection))
    });

    // Assert
    assert!(result.is_err());
    assert_eq!(writes.attempted, 0);
    assert_eq!(writes.best_effort_attempts, 0);
    assert_eq!(
        cassie
            .midge
            .projection_metadata(&projection)
            .unwrap()
            .unwrap()
            .source_checkpoint
            .as_deref(),
        Some("checkpoint-1")
    );
}

fn cloud_policy_case() -> (u64, NativeCommitObservation) {
    let path = std::env::temp_dir().join(format!(
        "cassie-replay-cloud-policy-{}",
        uuid::Uuid::new_v4()
    ));
    let config = CassieRuntimeConfig::default();
    let midge = cassie_storage::adapter::Midge::new_cloud_simulated_for_test(
        &path,
        &config.database,
        false,
    )
    .unwrap();
    let cassie = Cassie::new_with_midge_and_config(std::sync::Arc::new(midge), config).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE replay_policy_docs (title TEXT)",
            vec![],
        )
        .unwrap();
    let projection = cassie.midge.canonical_collection_name("replay_policy_docs");
    let (result, writes) =
        observe_native_commits(|| cassie.replay_projection_batch(batch(&projection)));
    let applied = result.unwrap().applied_event_count;
    cassie.shutdown();
    drop(session);
    drop(cassie);
    std::fs::remove_dir_all(path).unwrap();
    (applied, writes)
}

/// Refs #1630.
#[test]
fn should_apply_selected_cloud_policy_to_replay_commit() {
    // Arrange
    // Act
    let (applied, writes) = cloud_policy_case();

    // Assert
    assert_eq!(applied, 1);
    assert_eq!(writes.first_policy, Some("cloud_async"));
    assert_eq!(writes.best_effort_attempts, 0);
    assert_eq!(writes.primary_buffered_attempts, 0);
    assert_eq!(writes.cloud_async_attempts, writes.attempted, "{writes:?}");
    assert!(writes.column_maintenance_attempts > 0, "{writes:?}");
    assert!(writes.hash_maintenance_attempts > 1, "{writes:?}");
}

#[test]
fn should_attribute_every_replay_acknowledgement_commit_to_one_source() {
    // Arrange
    let (cassie, projection) = fixture();
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX replay_policy_title_idx ON replay_policy_docs USING btree (title)",
            vec![],
        )
        .unwrap();

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.replay_projection_batch(batch(&projection)));

    // Assert
    result.unwrap();
    let maintenance = writes.column_maintenance_attempts
        + writes.hash_maintenance_attempts
        + writes.time_series_maintenance_attempts;
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_attempts >= 1);
    assert_eq!(writes.attempted, writes.primary_attempts + maintenance);
    assert!(writes.maintenance_barrier_attempts <= maintenance);
}

#[test]
fn should_maintain_time_series_index_in_replay_commit_without_a_full_rebuild() {
    // Arrange
    let (cassie, _projection) = fixture();
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE replay_series_docs (id INT PRIMARY KEY, device TEXT NOT NULL, event_at TIMESTAMP NOT NULL)",
            vec![],
        )
        .unwrap();
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX replay_series_idx ON replay_series_docs USING time_series (event_at) WITH (bucket_width = '1 day', partition_by = device)",
            vec![],
        )
        .unwrap();
    let series = cassie.midge.canonical_collection_name("replay_series_docs");
    let replays = (1..=3_u64)
        .map(|round| {
            let mut replay = batch(&series);
            replay.batch_id = format!("batch-{round}");
            replay.events[0].event_id = format!("event-{round}");
            replay.events[0].checkpoint = format!("checkpoint-{round}");
            replay.events[0].position = Some(round);
            replay.events[0].document_id = format!("row-{}", round.min(2));
            replay.events[0].payload = Some(serde_json::json!({
                "id": round.min(2),
                "device": "d1",
                "event_at": format!("2026-01-0{round}T03:04:05Z"),
            }));
            replay
        })
        .collect::<Vec<_>>();

    // Act
    let mut applied = 0;
    let mut maintenance = 0;
    for replay in replays {
        let (result, writes) = observe_native_commits(|| cassie.replay_projection_batch(replay));
        applied += result.unwrap().applied_event_count;
        maintenance += writes.time_series_maintenance_attempts;
    }

    // Assert
    assert_eq!(applied, 3);
    assert_eq!(
        maintenance, 0,
        "a replay commit maintains the index inside its own transaction"
    );
    let rows = cassie
        .execute_sql(
            &session,
            "SELECT id FROM replay_series_docs WHERE device = 'd1' AND event_at >= '2026-01-02T00:00:00Z' AND event_at < '2026-01-04T00:00:00Z' ORDER BY id",
            vec![],
        )
        .unwrap();
    assert_eq!(rows.rows().len(), 1);
    assert_eq!(
        cassie.metrics()["time_series"]["fallback_scans"].as_u64(),
        Some(0),
        "the in-transaction index must stay readable without a row fallback"
    );
}

/// Refs #1350.
#[test]
fn should_publish_a_rollup_with_its_hashes_in_two_commits() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE events (device TEXT NOT NULL, at TIMESTAMP NOT NULL, amount INT NOT NULL)",
        "CREATE INDEX events_at ON events USING time_series (at) \
         WITH (bucket_width = '1 day', partition_by = device)",
        "INSERT INTO events VALUES ('a', '2026-01-01', 1), ('b', '2026-01-01', 2)",
        "CREATE ROLLUP daily ON events USING time_bucket('1 day', at) GROUP BY device \
         AGGREGATES COUNT(*) AS total, SUM(amount) AS amount_sum",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let source = cassie.midge.canonical_collection_name("events");
    let rollup = cassie.rollups_for_source(&source)[0]
        .output_collection
        .clone();
    let mut replay = batch(&source);
    replay.events[0].payload =
        Some(serde_json::json!({"device": "a", "at": "2026-01-01T01:00:00Z", "amount": 5}));

    // Act
    let (result, writes) = observe_native_commits(|| cassie.replay_projection_batch(replay));

    // Assert
    assert_eq!(result.unwrap().applied_event_count, 1);
    let rows = cassie
        .execute_sql(
            &session,
            "SELECT time_bucket('1 day', at) AS bucket, device, COUNT(*) AS total, \
             SUM(amount) AS amount_sum FROM events GROUP BY bucket, device ORDER BY bucket, device",
            vec![],
        )
        .unwrap();
    let totals = rows.rows().iter().map(|row| row[1..].to_vec());
    assert_eq!(
        totals.collect::<Vec<_>>(),
        [("a", 2, 6), ("b", 1, 2)].map(|(device, total, sum)| {
            vec![
                Value::String(device.to_owned()),
                Value::Int64(total),
                Value::Int64(sum),
            ]
        })
    );
    assert_eq!(
        cassie.metrics()["rollups"]["last_fallback_reason"].as_str(),
        Some("")
    );
    let root = cassie.midge.root_hash(&rollup).unwrap().unwrap();
    assert_eq!(root.row_count, 2);
    assert!(!cassie
        .midge
        .has_projection_hash_maintenance_debt(&rollup)
        .unwrap());
    assert!(!cassie.midge.has_rollup_maintenance_debt(&source).unwrap());
    // The rows and the rollup, each with its hashes.
    assert_eq!(writes.succeeded, 2, "{writes:?}");
}

/// The refresh marker of a table goes only once all of its rollups are current.
/// Refs #1350.
#[test]
fn should_refresh_every_rollup_before_the_marker_is_removed() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE events (device TEXT NOT NULL, at TIMESTAMP NOT NULL, amount INT NOT NULL)",
        "CREATE INDEX events_at ON events USING time_series (at) \
         WITH (bucket_width = '1 day', partition_by = device)",
        "INSERT INTO events VALUES ('a', '2026-01-01', 1)",
        "CREATE ROLLUP counts ON events USING time_bucket('1 day', at) GROUP BY device \
         AGGREGATES COUNT(*) AS total",
        "CREATE ROLLUP sums ON events USING time_bucket('1 day', at) GROUP BY device \
         AGGREGATES COUNT(*) AS total, SUM(amount) AS amount_sum",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let source = cassie.midge.canonical_collection_name("events");
    let mut replay = batch(&source);
    replay.events[0].payload =
        Some(serde_json::json!({"device": "a", "at": "2026-01-01T01:00:00Z", "amount": 5}));

    // Act
    cassie.replay_projection_batch(replay).unwrap();

    // Assert
    let generation = cassie.midge.collection_generation(&source).unwrap();
    let rollups = cassie.rollups_for_source(&source);
    assert_eq!(rollups.len(), 2);
    for rollup in rollups {
        assert!(rollup.is_fresh(generation), "{}", rollup.name);
        let rows = cassie.midge.scan_documents(&rollup.output_collection);
        assert_eq!(rows.unwrap()[0].payload["total"], 2, "{}", rollup.name);
    }
    assert!(!cassie.midge.has_rollup_maintenance_debt(&source).unwrap());
}

use std::path::Path;

use cassie_core::types::{DataType, FieldSchema, Schema};
use cntryl_midge::WriterState;
use serde_json::json;

use super::open_config_from;
use crate::adapter::documents::{DocumentWriteOp, ReplayBatchCommit};
use crate::adapter::Midge;

fn open_local_generation(directory: &Path, generation: &str) -> Midge {
    let config = open_config_from(directory, &|key| match key {
        "CASSIE_STORAGE_MODE" => Some("local".to_owned()),
        "CASSIE_STORAGE_WRITER_GENERATION" => Some(generation.to_owned()),
        _ => None,
    })
    .expect("configure local writer handoff");
    let writer = Midge::open_with_write_policy(
        config.open_options,
        "postgres",
        config.write_policy,
        config.writer_handoff.is_some(),
    )
    .expect("open local writer");
    writer.bootstrap_families().expect("open Cassie families");
    writer
}

#[test]
fn should_preserve_buffered_row_and_checkpoint_through_local_writer_handoff() {
    // Arrange
    let directory =
        std::env::temp_dir().join(format!("cassie-writer-handoff-{}", uuid::Uuid::new_v4()));
    let first = open_local_generation(&directory, "1");
    let collection = first.canonical_collection_name("handoff_items");
    first
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "item".to_owned(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create replay collection");
    let original = first
        .projection_metadata(&collection)
        .expect("read initial checkpoint")
        .expect("registered projection");
    let mut metadata = original.clone();
    metadata.source_identity = Some("events".to_owned());
    metadata.source_checkpoint = Some("checkpoint-1".to_owned());
    metadata.source_position = Some(1);
    metadata.last_applied_event_id = Some("event-1".to_owned());
    metadata.replay_batch_id = Some("batch-1".to_owned());
    metadata.applied_event_count = 1;
    let payload = json!({"item": "acknowledged"});
    first
        .apply_projection_replay_batch(
            &collection,
            vec![DocumentWriteOp::Put {
                id: "row-1".to_owned(),
                payload: payload.clone(),
            }],
            ReplayBatchCommit {
                expected_metadata: Some(original),
                metadata,
                source_identity: "events".to_owned(),
                batch_id: "batch-1".to_owned(),
                observed_events: vec![("event-1".to_owned(), false)],
                new_event_ids: vec!["event-1".to_owned()],
            },
            first.write_options_replayable(),
            Vec::new(),
            false,
        )
        .expect("acknowledge buffered replay");

    // Act
    let replacement = open_local_generation(&directory, "2");
    let retired_write = first.put_document(
        &collection,
        Some("retired-write".to_owned()),
        json!({"item": "retired"}),
    );
    let committed_row = replacement.get_document(&collection, "row-1").unwrap();
    let checkpoint = replacement
        .projection_metadata(&collection)
        .expect("read replacement checkpoint")
        .expect("retained projection");

    // Assert
    assert_eq!(first.engine.writer_state(), WriterState::Retired);
    assert_eq!(replacement.engine.writer_state(), WriterState::Serving);
    assert!(retired_write.is_err());
    assert_eq!(committed_row.unwrap().payload, payload);
    assert_eq!(
        checkpoint.source_checkpoint.as_deref(),
        Some("checkpoint-1")
    );
    assert_eq!(checkpoint.source_position, Some(1));
    assert_eq!(checkpoint.last_applied_event_id.as_deref(), Some("event-1"));
    assert_eq!(checkpoint.replay_batch_id.as_deref(), Some("batch-1"));
    assert!(replacement
        .has_projection_event(&collection, "events", "event-1")
        .expect("read replacement replay event ledger"));
    assert!(replacement
        .get_document(&collection, "retired-write")
        .unwrap()
        .is_none());
    drop(first);
    drop(replacement);
    std::fs::remove_dir_all(directory).expect("remove local storage directory");
}

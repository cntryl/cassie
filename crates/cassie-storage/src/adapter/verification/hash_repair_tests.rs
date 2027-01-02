//! A repair of the hashes of a table that does not fit the memory budget.
//! Refs #2808.

use super::{write_row_hash_record_to_tx, Midge};
use crate::adapter::{CassieError, NativePublicationControlScope, QueryStorageRequest};
use crate::catalog::ProjectionVerificationState;
use cassie_core::types::{DataType, FieldSchema, Schema};
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

const BUDGET: usize = 1_024 * 1_024;
const ROWS: usize = 2_500;

/// A table whose row hashes are all wrong. One of them has no row, and the last
/// row takes `last_row` bytes.
fn damaged_table(last_row: usize) -> (Midge, String) {
    let midge = Midge::new_in_memory("postgres").expect("open memory storage");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "body".to_owned(),
            data_type: DataType::Text,
            nullable: true,
        }],
    };
    let collection = midge.canonical_collection_name("repaired");
    midge
        .create_collection(&collection, schema)
        .expect("create table");
    let rows = (0..ROWS)
        .map(|id| {
            let bytes = if id + 1 == ROWS { last_row } else { 8 };
            let payload = serde_json::json!({"body": "x".repeat(bytes)});
            (format!("row-{id:04}"), payload)
        })
        .collect();
    midge
        .write_fresh_projection_output_rows(&collection, rows)
        .expect("write rows");
    let mut hashes = midge.list_row_hashes(&collection).expect("row hashes");
    let mut orphan = hashes[0].clone();
    "orphan".clone_into(&mut orphan.row_id);
    hashes.push(orphan);
    for batch in hashes.chunks_mut(1_000) {
        let mut tx = midge
            .begin_data_rw_tx_for(&collection)
            .expect("begin write");
        for hash in batch {
            hash.digest = "0".repeat(32);
            write_row_hash_record_to_tx(&mut tx, hash).expect("stage damage");
        }
        tx.commit(midge.write_options_buffered())
            .expect("commit damage");
    }
    (midge, collection)
}

/// The result and the peak of a repair by a statement with [`BUDGET`].
fn repair(midge: &Midge, collection: &str) -> (Result<(), CassieError>, usize) {
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: BUDGET,
            ..ExecutionSettings::default()
        },
        std::time::Instant::now(),
    );
    let _scope = NativePublicationControlScope::enter(Some(&controls.storage_request()));
    let repaired = midge.repair_projection_hashes(collection).map(drop);
    (repaired, controls.peak_query_memory_bytes())
}

fn state(midge: &Midge, collection: &str) -> ProjectionVerificationState {
    midge
        .verify_projection_integrity(collection, true, false, false)
        .expect("verify")
        .state
}

#[test]
fn should_repair_more_hashes_than_the_budget_holds() {
    // Arrange
    let (midge, collection) = damaged_table(8);
    let before = state(&midge, &collection);

    // Act
    let (repaired, peak) = repair(&midge, &collection);

    // Assert
    repaired.expect("the repair streams");
    assert!(peak <= BUDGET, "peak of {peak}");
    assert_eq!(before, ProjectionVerificationState::Failed);
    assert_eq!(
        state(&midge, &collection),
        ProjectionVerificationState::Verified
    );
    let hashes = midge.list_row_hashes(&collection).expect("row hashes");
    assert_eq!(hashes.len(), ROWS);
    let metadata = midge.projection_metadata(&collection).unwrap().unwrap();
    assert_eq!(metadata.hashes.root.row_count, ROWS as u64);
    assert_eq!(
        metadata.hashes.root.state,
        ProjectionVerificationState::Current
    );
}

#[test]
fn should_not_verify_a_table_whose_repair_stopped_halfway() {
    // Arrange
    let (midge, collection) = damaged_table(2 * BUDGET);

    // Act
    let (refused, _) = repair(&midge, &collection);
    let root = midge.root_hash(&collection).expect("read root");
    let hashes = midge.list_row_hashes(&collection).expect("row hashes");
    let stopped = state(&midge, &collection);
    let metadata = midge.projection_metadata(&collection).unwrap().unwrap();
    midge
        .repair_projection_hashes(&collection)
        .expect("repair without a budget");

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    let repaired = |hash: &super::RowHashRecord| hash.digest != "0".repeat(32);
    assert!(hashes.iter().any(repaired) && !hashes.iter().all(repaired));
    assert!(root.is_none());
    assert_eq!(stopped, ProjectionVerificationState::Failed);
    assert_eq!(
        metadata.hashes.root.state,
        ProjectionVerificationState::Stale
    );
    assert_eq!(
        state(&midge, &collection),
        ProjectionVerificationState::Verified
    );
}

#[test]
fn should_verify_a_table_by_its_short_name() {
    // Arrange
    let (midge, collection) = damaged_table(8);
    midge
        .repair_projection_hashes(&collection)
        .expect("repair without a budget");

    // Act
    let (short, full) = (state(&midge, "repaired"), state(&midge, &collection));

    // Assert
    assert_eq!(short, ProjectionVerificationState::Verified);
    assert_eq!(full, ProjectionVerificationState::Verified);
}

/// Refs #2857.
#[test]
fn should_end_a_hash_repair_behind_a_held_write_gate_at_its_deadline() {
    // Arrange
    let (midge, collection) = damaged_table(8);
    let midge = std::sync::Arc::new(midge);
    let gate = midge.collection_write_gate(&collection);
    let held = gate.lock();
    let (repairing, repaired_collection) = (std::sync::Arc::clone(&midge), collection.clone());
    let (finished, outcome) = std::sync::mpsc::channel();

    // Act
    let worker = std::thread::spawn(move || {
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_timeout_ms: 20,
                ..ExecutionSettings::default()
            },
            std::time::Instant::now(),
        );
        let _scope = NativePublicationControlScope::enter(Some(&controls.storage_request()));
        let repaired = repairing.repair_projection_hashes(&repaired_collection);
        finished
            .send(repaired.map(drop))
            .expect("report the repair");
    });
    let repaired = outcome.recv_timeout(std::time::Duration::from_secs(10));
    drop(held);
    worker.join().expect("repair worker");

    // Assert
    let error = repaired
        .expect("the wait ends at the deadline")
        .expect_err("the gate is still held");
    assert!(matches!(error, CassieError::DeadlineExceeded));
    assert_eq!(
        state(&midge, &collection),
        ProjectionVerificationState::Failed
    );
    assert!(repair(&midge, &collection).0.is_ok());
}

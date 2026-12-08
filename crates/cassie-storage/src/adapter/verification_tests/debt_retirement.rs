//! Exact debt ownership during the eager buffered SQL hash publication.

use super::{FieldSchema, Midge, Schema, BEFORE_REPLAYABLE_ROOT_COMMIT};
use crate::adapter::maintenance::PROJECTION_HASH_ARTIFACT;
use cassie_core::types::DataType;
use std::sync::Arc;

fn fixture() -> (Arc<Midge>, String, u64, u64) {
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory fixture"));
    let collection = midge.canonical_collection_name("eager_hash_debt");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: DataType::Int,
                    nullable: false,
                }],
            },
        )
        .expect("create source");
    midge
        .put_document(
            &collection,
            Some("row".to_owned()),
            serde_json::json!({"value": 1}),
        )
        .expect("publish source row");
    let relation = midge
        .row_schema(&collection)
        .expect("row schema")
        .relation_id;
    let generation = midge
        .collection_generation(&collection)
        .expect("generation");
    (midge, collection, relation, generation)
}

fn write_hash_debt(midge: &Midge, collection: &str, generation: u64) {
    let mut tx = midge
        .begin_data_rw_tx_for(collection)
        .expect("data transaction");
    Midge::record_projection_hash_maintenance_debt_in_tx(&mut tx, collection, generation)
        .expect("stage hash debt");
    tx.commit(midge.write_options_buffered())
        .expect("publish hash debt");
}

fn read_key(midge: &Midge, collection: &str, key: &[u8]) -> Option<Vec<u8>> {
    let tx = midge
        .begin_data_readonly_tx_for(collection)
        .expect("data read transaction");
    tx.get(key)
        .expect("read native key")
        .map(|value| value.to_vec())
}

#[test]
fn should_preserve_same_byte_debt_replaced_during_eager_hash_publication() {
    // Arrange
    let (midge, collection, relation, generation) = fixture();
    write_hash_debt(&midge, &collection, generation);
    let debt_key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let debt = read_key(&midge, &collection, &debt_key).expect("durable debt");
    let metadata_key = Midge::projection_key(&collection);
    let metadata = read_key(&midge, &collection, &metadata_key);
    let writer = Arc::clone(&midge);
    let writer_collection = collection.clone();
    let writer_key = debt_key.clone();
    let replacement = debt.clone();
    BEFORE_REPLAYABLE_ROOT_COMMIT.with(|slot| {
        slot.replace(Some(Box::new(move || {
            let mut tx = writer
                .begin_data_rw_tx_for(&writer_collection)
                .expect("replacement transaction");
            tx.put(writer_key, replacement, None)
                .expect("stage exact same debt bytes");
            tx.commit(writer.write_options_buffered())
                .expect("publish same-byte replacement");
        })));
    });

    // Act
    let result =
        midge.refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation);

    // Assert
    assert!(
        matches!(
            result,
            Err(crate::adapter::CassieError::Native(
                cntryl_midge::MidgeError::WriteConflict(_)
            ))
        ),
        "{result:?}"
    );
    assert_eq!(read_key(&midge, &collection, &debt_key), Some(debt));
    assert_eq!(read_key(&midge, &collection, &metadata_key), metadata);
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_none());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

#[test]
fn should_preserve_debt_for_a_different_generation_during_eager_hash_publication() {
    // Arrange
    let (midge, collection, relation, generation) = fixture();
    write_hash_debt(&midge, &collection, generation + 1);
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let debt = read_key(&midge, &collection, &key).expect("durable debt");

    // Act
    midge
        .refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
        .expect("publish the current generation's hashes");

    // Assert
    assert_eq!(read_key(&midge, &collection, &key), Some(debt));
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_some());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

#[test]
fn should_leave_malformed_debt_for_recovery_after_eager_hash_publication() {
    // Arrange
    let (midge, collection, relation, _) = fixture();
    let key = Midge::maintenance_debt_key(&collection, PROJECTION_HASH_ARTIFACT);
    let malformed = b"not a debt record".to_vec();
    let mut tx = midge
        .begin_data_rw_tx_for(&collection)
        .expect("data transaction");
    tx.put(key.clone(), malformed.clone(), None)
        .expect("stage malformed debt");
    tx.commit(midge.write_options_buffered())
        .expect("publish malformed debt");

    // Act
    midge
        .refresh_replayable_sql_maintenance_after_commit(&collection, 0, &[], relation)
        .expect("publish the hashes without retiring the malformed marker");

    // Assert
    assert_eq!(read_key(&midge, &collection, &key), Some(malformed));
    assert!(read_key(&midge, &collection, &Midge::root_hash_key(&collection)).is_some());
    assert!(midge
        .projection_manifest_snapshot(&collection, true)
        .is_err());
}

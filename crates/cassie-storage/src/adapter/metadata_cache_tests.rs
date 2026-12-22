//! Cached metadata decodes return what the snapshot's own read decodes.
use std::sync::Arc;

use cassie_core::types::{DataType, FieldSchema, Schema};

use super::{read_owned, read_shared};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{AdapterTransaction, Midge, TransactionMode};
use crate::row_blob::RowSchema;

fn qty() -> FieldSchema {
    FieldSchema {
        name: "qty".to_owned(),
        data_type: DataType::BigInt,
        nullable: false,
    }
}

fn fixture() -> (Midge, String) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    midge
        .create_collection(
            "meta_rows",
            Schema {
                fields: vec![qty()],
            },
        )
        .expect("heap");
    let name = midge.canonical_collection_name("meta_rows");
    (midge, name)
}

fn snapshot(midge: &Midge) -> AdapterTransaction {
    let family = midge.database_family("postgres").expect("family").id();
    midge
        .begin_adapter_tx(family, TransactionMode::ReadOnly)
        .expect("snapshot")
}

fn epoch(midge: &Midge) -> Option<u64> {
    snapshot(midge).exact_snapshot().map(|(_, epoch)| epoch)
}

fn hits(tx: &AdapterTransaction) -> u64 {
    tx.exact_snapshot()
        .map_or(0, |(epochs, _)| epochs.metadata.metrics().hits)
}

fn field_names(midge: &Midge, name: &str) -> Vec<String> {
    let tx = snapshot(midge);
    let schema = Midge::load_row_schema_from_tx(&tx, name)
        .expect("read")
        .expect("schema");
    schema.fields.into_iter().map(|field| field.name).collect()
}

#[test]
fn should_advance_the_epoch_for_a_commit_without_row_writes() {
    // Arrange
    let (midge, _) = fixture();
    let before = epoch(&midge).expect("quiet epoch");

    // Act
    midge
        .create_collection(
            "meta_other",
            Schema {
                fields: vec![qty()],
            },
        )
        .expect("heap");
    let after = epoch(&midge).expect("quiet epoch");

    // Assert
    assert!(after > before, "{after} after {before}");
}

#[test]
fn should_serve_a_repeated_metadata_read_at_one_epoch() {
    // Arrange
    let (midge, name) = fixture();
    let first = field_names(&midge, &name);
    let tx = snapshot(&midge);
    let before = hits(&tx);

    // Act
    let second = Midge::load_row_schema_from_tx(&tx, &name)
        .expect("read")
        .expect("schema");

    // Assert
    assert_eq!(
        second
            .fields
            .iter()
            .map(|field| &field.name)
            .collect::<Vec<_>>(),
        first.iter().collect::<Vec<_>>()
    );
    assert_eq!(hits(&tx), before + 1);
}

#[test]
fn should_read_an_added_column_after_a_cached_read() {
    // Arrange
    let (midge, name) = fixture();
    let _ = field_names(&midge, &name);
    let _ = field_names(&midge, &name);
    let mut note = qty();
    note.name = "note".to_owned();
    note.data_type = DataType::Text;
    note.nullable = true;
    midge
        .alter_collection_add_column(&name, note)
        .expect("add column");

    // Act
    let after = field_names(&midge, &name);

    // Assert
    assert_eq!(after, ["qty", "note"]);
}

#[test]
fn should_charge_a_cached_decode_as_a_stored_decode() {
    // Arrange
    let (midge, name) = fixture();
    let key = Midge::row_schema_key(&name);
    let owner = TestRequest::default();
    let request = owner.context();
    let tx = snapshot(&midge);
    let stored = read_shared::<RowSchema>(&tx, &key, Some(&request), "row schema")
        .expect("read")
        .expect("schema");
    let stored_bytes = owner.current_query_memory_bytes();
    drop(stored);
    let before = hits(&tx);

    // Act
    let cached = read_shared::<RowSchema>(&tx, &key, Some(&request), "row schema")
        .expect("read")
        .expect("schema");

    // Assert
    assert_eq!(hits(&tx), before + 1);
    assert_eq!(owner.current_query_memory_bytes(), stored_bytes);
    assert_eq!(
        cached.value.relation_id,
        midge.row_schema(&name).expect("schema").relation_id
    );
}

#[test]
fn should_bypass_the_cache_for_a_snapshot_without_an_epoch() {
    // Arrange
    let (midge, name) = fixture();
    let key = Midge::row_schema_key(&name);
    let family = midge.database_family("postgres").expect("family").id();
    let writable = midge
        .begin_adapter_tx(family, TransactionMode::ReadWrite)
        .expect("writable");

    // Act
    let first = read_owned(&writable, &key, |raw| Ok(Arc::<[u8]>::from(raw))).expect("read");
    let second = read_owned(&writable, &key, |raw| Ok(Arc::<[u8]>::from(raw))).expect("read");

    // Assert
    assert!(writable.exact_snapshot().is_none());
    assert_eq!(first, second);
    assert!(first.is_some());
}

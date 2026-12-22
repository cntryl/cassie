//! Table versions name the rows a snapshot reads from the listed relations.
use std::sync::Arc;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{Midge, NativeStatementSnapshot, StorageFamily};

struct Fixture {
    midge: Arc<Midge>,
    read: u64,
    unrelated: u64,
}

fn fixture() -> Fixture {
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory fixture"));
    midge.ensure_families_ready().expect("families");
    let [read, unrelated] = ["read_rows", "unrelated_rows"].map(|name| {
        let qty = FieldSchema {
            name: "qty".to_owned(),
            data_type: DataType::BigInt,
            nullable: false,
        };
        midge
            .create_collection(name, Schema { fields: vec![qty] })
            .expect("collection");
        put(&midge, name, 1);
        midge.row_schema(name).expect("row schema").relation_id
    });
    Fixture {
        midge,
        read,
        unrelated,
    }
}

fn put(midge: &Midge, collection: &str, qty: i64) {
    midge
        .put_document(collection, Some("row".to_owned()), json!({ "qty": qty }))
        .expect("write row");
}

fn snapshot(midge: &Arc<Midge>) -> Arc<NativeStatementSnapshot> {
    let request = TestRequest::default();
    NativeStatementSnapshot::capture(midge, "postgres", &request.context(), false)
        .expect("statement snapshot")
}

#[test]
fn should_keep_a_table_version_across_an_unrelated_write() {
    // Arrange
    let Fixture {
        midge,
        read,
        unrelated,
    } = fixture();
    let before = snapshot(&midge);

    // Act
    put(&midge, "unrelated_rows", 2);
    let after = snapshot(&midge);

    // Assert
    assert!(before.table_version(&[read]).is_some());
    assert_eq!(before.table_version(&[read]), after.table_version(&[read]));
    assert_ne!(
        before.table_version(&[unrelated]),
        after.table_version(&[unrelated])
    );
}

#[test]
fn should_change_a_joint_version_when_any_listed_table_changes() {
    // Arrange
    let Fixture {
        midge,
        read,
        unrelated,
    } = fixture();
    let before = snapshot(&midge).table_version(&[read, unrelated]);

    // Act
    put(&midge, "read_rows", 2);
    let after = snapshot(&midge).table_version(&[read, unrelated]);

    // Assert
    assert!(before.is_some());
    assert!(after > before);
}

#[test]
fn should_give_an_older_snapshot_no_version_of_a_changed_table() {
    // Arrange
    let Fixture { midge, read, .. } = fixture();
    let older = snapshot(&midge);

    // Act
    put(&midge, "read_rows", 2);

    // Assert
    assert_eq!(older.table_version(&[read]), None);
}

#[test]
fn should_change_every_table_version_when_a_legacy_document_is_deleted() {
    // Arrange
    let Fixture { midge, read, .. } = fixture();
    let collection = midge.canonical_collection_name("read_rows");
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::doc_key(&collection, "legacy"),
            br#"{"qty":5}"#,
        )
        .expect("legacy document");
    let before = snapshot(&midge).table_version(&[read]);

    // Act
    let deleted = midge
        .delete_document("read_rows", "legacy")
        .expect("delete legacy document");
    let after = snapshot(&midge).table_version(&[read]);

    // Assert
    assert!(deleted);
    assert!(before.is_some());
    assert!(after > before);
}

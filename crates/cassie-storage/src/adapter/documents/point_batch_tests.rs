use std::sync::Arc;

use super::{DocumentBatchReader, FIRST_BATCH_ROWS};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{CassieError, Midge, StorageFamily, StorageRequestContext};
use cassie_core::request::RequestMemoryReservation;
use cassie_core::types::{DataType, FieldSchema, Schema};

const COLLECTION: &str = "batched_rows";
const ROWS: usize = 100;

fn id(row: usize) -> String {
    format!("row-{row:04}")
}

fn fixture(body: usize) -> Arc<Midge> {
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory Midge"));
    midge.ensure_families_ready().expect("storage families");
    let field = |name: &str, data_type| FieldSchema {
        name: name.to_owned(),
        data_type,
        nullable: true,
    };
    let fields = vec![field("n", DataType::BigInt), field("body", DataType::Text)];
    midge
        .create_collection(COLLECTION, Schema { fields })
        .expect("collection");
    let rows = (0..ROWS).map(|row| {
        let payload = serde_json::json!({"n": row, "body": "x".repeat(body)});
        (Some(id(row)), payload)
    });
    midge
        .put_documents(COLLECTION, rows.collect())
        .expect("rows");
    midge
}

/// Moves a row to the key that older versions wrote.
fn store_under_the_old_key(midge: &Midge, id: &str) {
    let collection = midge.canonical_collection_name(COLLECTION);
    let schema = midge.row_schema(&collection).expect("row schema");
    let key = Midge::row_key(schema.relation_id, id);
    let family = StorageFamily::Data;
    let raw = midge.raw_get(family, &key).expect("read row").expect("row");
    midge
        .raw_put(family, &Midge::doc_key(&collection, id), &raw)
        .expect("old key");
    midge.raw_delete(family, &key).expect("remove the new key");
}

fn read_all(
    reader: &mut DocumentBatchReader<'_>,
    rows: usize,
    controls: &StorageRequestContext<'_>,
) -> Vec<Option<String>> {
    (0..rows)
        .map(|_| {
            let row = reader.next(controls).expect("queued row");
            row.map(|row| format!("{}={}", row.id, row.payload["n"]))
        })
        .collect()
}

#[test]
fn should_return_batched_rows_in_the_order_of_their_ids() {
    // Arrange
    let midge = fixture(10);
    store_under_the_old_key(&midge, &id(7));
    midge.delete_document(COLLECTION, &id(8)).expect("delete");
    let mut ids = (0..ROWS).rev().map(id).collect::<Vec<_>>();
    ids.extend([id(7), id(7), "missing".to_owned(), id(3)]);
    let request = TestRequest::with_budget(1024 * 1024);
    let expected = ids
        .iter()
        .map(|id| {
            let row = midge.get_document(COLLECTION, id).expect("single read");
            row.map(|row| format!("{}={}", row.id, row.payload["n"]))
        })
        .collect::<Vec<_>>();

    // Act
    let mut reader = midge.open_document_batch_reader(COLLECTION).expect("open");
    for id in &ids {
        reader.queue(id);
    }
    let rows = read_all(&mut reader, ids.len(), &request.context());

    // Assert
    assert_eq!(rows, expected);
    assert_eq!(rows.iter().filter(|row| row.is_none()).count(), 2);
    assert_eq!(rows[ROWS].as_deref(), Some("row-0007=7"));
    assert!(matches!(
        reader.next(&request.context()),
        Err(CassieError::Execution(_))
    ));
}

#[test]
fn should_read_one_row_at_a_time_when_memory_does_not_admit_a_batch() {
    // Arrange
    let midge = fixture(1_000);
    let ids = (0..ROWS).map(id).collect::<Vec<_>>();
    let request = TestRequest::with_budget(8 * 1_000);

    // Act
    let mut reader = midge.open_document_batch_reader(COLLECTION).expect("open");
    for id in &ids {
        reader.queue(id);
    }
    let rows = read_all(&mut reader, ids.len(), &request.context());

    // Assert
    assert_eq!(rows.iter().flatten().count(), ROWS);
    assert_eq!(rows[99].as_deref(), Some("row-0099=99"));
    assert_eq!(reader.window, 1);
}

#[test]
fn should_charge_rows_read_ahead_until_they_are_returned() {
    // Arrange
    let midge = fixture(1_000);
    let ids = (0..FIRST_BATCH_ROWS).map(id).collect::<Vec<_>>();
    let request = TestRequest::with_budget(1024 * 1024);
    let mut reader = midge.open_document_batch_reader(COLLECTION).expect("open");
    for id in &ids {
        reader.queue(id);
    }

    // Act
    let _first = read_all(&mut reader, 1, &request.context());
    let ahead = reader.memory.as_ref().map(RequestMemoryReservation::bytes);
    let _rest = read_all(&mut reader, ids.len() - 1, &request.context());

    // Assert
    assert!(ahead.is_some_and(|bytes| bytes > FIRST_BATCH_ROWS * 1_000));
    assert!(reader.memory.is_none());
}

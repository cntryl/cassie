use std::sync::Arc;

use super::{take_row_read_calls_for_test, DocumentBatchReader};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{
    CassieError, Midge, NativeStatementReadScope, NativeStatementSnapshot, StorageFamily,
    StorageOverlay, StorageRequestContext,
};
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

fn queued<'a>(midge: &Arc<Midge>, ids: &'a [String]) -> DocumentBatchReader<'a> {
    let mut reader = midge.open_document_batch_reader(COLLECTION).expect("open");
    for id in ids {
        reader.queue(id);
    }
    reader
}

#[test]
fn should_read_one_row_at_a_time_when_memory_does_not_admit_a_batch() {
    // Arrange
    let midge = fixture(1_000);
    let ids = (0..ROWS).map(id).collect::<Vec<_>>();
    let request = TestRequest::with_budget(4 * 1_000);
    let _setup = take_row_read_calls_for_test();

    // Act
    let mut reader = queued(&midge, &ids);
    let rows = read_all(&mut reader, ids.len(), &request.context());

    // Assert
    assert_eq!(rows.iter().flatten().count(), ROWS);
    assert_eq!(rows[99].as_deref(), Some("row-0099=99"));
    assert_eq!(take_row_read_calls_for_test(), ROWS);
    assert_eq!(request.memory_refusals(), 0);
}

#[test]
fn should_learn_the_size_of_a_row_before_reading_ahead() {
    // Arrange
    let midge = fixture(1_000);
    let ids = (0..ROWS).map(id).collect::<Vec<_>>();
    let request = TestRequest::with_budget(1024 * 1024);
    let mut reader = queued(&midge, &ids);

    // Act
    let _first = read_all(&mut reader, 1, &request.context());
    let after_first = reader.fetched.len();
    let _second = read_all(&mut reader, 1, &request.context());
    let after_second = reader.fetched.len();

    // Assert
    assert_eq!((after_first, after_second), (0, 7));
}

#[test]
fn should_not_read_ahead_while_every_row_was_missing() {
    // Arrange
    let midge = fixture(1_000);
    let mut ids = (0..10).map(|n| format!("gone-{n}")).collect::<Vec<_>>();
    ids.extend((0..ROWS).map(id));
    let request = TestRequest::with_budget(1024 * 1024);
    let mut reader = queued(&midge, &ids);

    // Act
    let missing = read_all(&mut reader, 10, &request.context());
    let _first = read_all(&mut reader, 1, &request.context());

    // Assert
    assert!(missing.iter().all(Option::is_none));
    assert_eq!(reader.fetched.len(), 0);
}

#[test]
fn should_release_the_charge_of_each_row_as_it_is_returned() {
    // Arrange
    let midge = fixture(1_000);
    let ids = (0..ROWS).map(id).collect::<Vec<_>>();
    let request = TestRequest::with_budget(1024 * 1024);
    let mut reader = queued(&midge, &ids);

    for _ in &ids {
        // Act
        let _row = read_all(&mut reader, 1, &request.context());

        // Assert
        let ahead = reader.fetched.iter().filter_map(|(_, raw)| raw.as_ref());
        assert_eq!(
            request.current_query_memory_bytes(),
            ahead.map(bytes::Bytes::len).sum::<usize>()
        );
    }
}

#[test]
fn should_hide_truncated_rows_from_a_batch() {
    // Arrange
    let midge = fixture(10);
    let collection = midge.canonical_collection_name(COLLECTION);
    let relation = midge.row_schema(&collection).expect("schema").relation_id;
    let ids = (0..20).map(id).collect::<Vec<_>>();
    let request = TestRequest::default();
    let mut overlay = StorageOverlay::default();
    overlay.stage_truncated_range_for_test(
        Midge::row_key(relation, &id(5)),
        Midge::row_key(relation, &id(10)),
    );
    let staged = overlay
        .copy_checkpoint_snapshot(&request.context())
        .expect("staged ranges");
    let snapshot = NativeStatementSnapshot::capture(&midge, "postgres", &request.context(), false)
        .expect("snapshot");
    let _scope = NativeStatementReadScope::enter(Some(&snapshot), staged);

    // Act
    let mut reader = queued(&midge, &ids);
    let rows = read_all(&mut reader, ids.len(), &request.context());

    // Assert
    let hidden = (0..20).filter(|row| rows[*row].is_none());
    assert_eq!(hidden.collect::<Vec<_>>(), (5..10).collect::<Vec<_>>());
}

/// Reads every row while the caller reserves memory for it, and returns the
/// first budget from `least` up that refused the caller.
fn first_refusal(midge: &Arc<Midge>, least: usize, per_row: usize, keep: bool) -> Option<usize> {
    let ids = (0..ROWS).map(id).collect::<Vec<_>>();
    (least..least + 200_000).step_by(499).find(|budget| {
        let request = TestRequest::with_budget(*budget);
        let mut reader = queued(midge, &ids);
        let mut kept = Vec::new();
        ids.iter().any(|_| {
            let _row = read_all(&mut reader, 1, &request.context());
            let reservation = request.context().reserve_query_memory(per_row);
            let refused = reservation.is_err();
            if keep {
                kept.extend(reservation);
            }
            refused
        })
    })
}

#[test]
fn should_leave_the_memory_that_the_caller_needs_for_each_row() {
    // Arrange
    let midge = fixture(1_000);

    // Act
    let refused = first_refusal(&midge, 3_000, 3_000, false);

    // Assert
    assert_eq!(refused, None);
}

#[test]
fn should_give_memory_back_to_a_caller_that_keeps_rows() {
    // Arrange
    let midge = fixture(1_000);

    // Act
    let refused = first_refusal(&midge, 1_500 * ROWS, 1_500, true);

    // Assert
    assert_eq!(refused, None);
}

//! A cursor that reads only named rows returns them as a scan would, and
//! touches no other row.

use std::sync::Arc;

use cassie_core::types::lanes::RawLanes;
use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{LanePage, MidgeRowCursor, NamedRows};
use crate::catalog::collections::{CollectionMeta, CollectionStorageMode};
use cassie_runtime::controls::scan_control::{
    query_scan_control_test_guard, set_query_scan_cancellation_after_entries,
};

use super::{CassieError, Midge, RowDecode};

const TABLE: &str = "named_rows";

fn fixture(storage_mode: CollectionStorageMode) -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = [("qty", DataType::Int), ("note", DataType::Text)]
        .into_iter()
        .map(|(name, data_type)| FieldSchema {
            name: name.to_owned(),
            data_type,
            nullable: true,
        })
        .collect();
    midge
        .create_collection_with_meta(
            TABLE,
            &Schema { fields },
            &CollectionMeta::new_with_storage_mode(TABLE, None, storage_mode),
        )
        .expect("table");
    midge
}

fn put(midge: &Midge, id: &str, document: serde_json::Value) {
    midge
        .put_document(TABLE, Some(id.to_owned()), document)
        .expect("row");
}

fn seed(midge: &Midge) {
    for (qty, id) in ["a", "b", "c", "d", "e", "f"].into_iter().enumerate() {
        put(midge, id, json!({"qty": qty, "note": format!("note {id}")}));
    }
}

fn named(ids: &[&str]) -> Arc<NamedRows> {
    let ids = ids.iter().map(|id| (*id).to_owned()).collect();
    Arc::new(NamedRows::new(ids, Vec::new()))
}

fn cursor(midge: &Midge) -> MidgeRowCursor {
    let fields = vec!["qty".to_owned(), "note".to_owned()];
    midge
        .open_row_cursor(TABLE, RowDecode::ProjectedHistorical(fields))
        .expect("open")
        .expect("cursor")
}

fn quantities(page: &LanePage) -> &[i64] {
    let lane = page
        .fields()
        .iter()
        .position(|field| field == "qty")
        .expect("selected field");
    match &page.lanes()[lane] {
        RawLanes::I64 { values, .. } => values,
        other => panic!("expected an integer lane, found {other:?}"),
    }
}

#[test]
fn should_return_only_the_named_rows_in_scan_order() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    seed(&midge);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge);
    let before = midge.query_scan_entries_for_diagnostics();

    // Act
    let restricted = source.restrict_to(named(&["e", "missing", "b", "d"]));
    let head = source
        .next_accounted_rows(&midge, 2, &request)
        .expect("head");
    let tail = source
        .next_accounted_rows(&midge, 2, &request)
        .expect("tail");
    let end = source
        .next_accounted_rows(&midge, 2, &request)
        .expect("end");

    // Assert
    let rows = head
        .iter()
        .chain(&tail)
        .map(|row| (row.id(), row.document().payload.clone()))
        .collect::<Vec<_>>();
    assert!(restricted);
    assert_eq!(
        rows,
        [
            ("b", json!({"qty": 1, "note": "note b"})),
            ("d", json!({"qty": 3, "note": "note d"})),
            ("e", json!({"qty": 4, "note": "note e"})),
        ]
    );
    assert!(end.is_empty());
    assert_eq!(midge.query_scan_entries_for_diagnostics() - before, 4);
}

/// Refs #1870
#[test]
fn should_override_only_the_selected_instance_sequential_lane_read() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let document_fixture = fixture(CollectionStorageMode::RowStore);
    let direct_fixture = fixture(CollectionStorageMode::RowStore);
    for midge in [&document_fixture, &direct_fixture] {
        put(midge, "a", json!({"qty": 1, "note": null}));
        put(midge, "b", json!({"qty": 2, "note": "second"}));
    }
    let owner = TestRequest::default();
    let request = owner.context();
    let mut sequential = cursor(&document_fixture);
    let mut direct = cursor(&direct_fixture);
    let mut restricted = cursor(&document_fixture);
    assert!(restricted.restrict_to(named(&["b"])));

    // Act
    document_fixture.set_sequential_lanes_enabled_for_test(false);
    let declined = sequential
        .try_next_lanes_with_integer_filter(&document_fixture, 1, &request, "qty", 1..=2)
        .expect("decline sequential lanes");
    let documents = sequential
        .try_next_typed_documents(&document_fixture, 1, &request)
        .expect("typed document read")
        .expect("eligible documents");
    let direct = direct
        .try_next_lanes(&direct_fixture, 1, &request)
        .expect("unrelated instance read")
        .expect("eligible lanes");
    let restricted = restricted
        .try_next_lanes(&document_fixture, 1, &request)
        .expect("named read")
        .expect("eligible named lanes");
    document_fixture.set_sequential_lanes_enabled_for_test(true);
    let resumed = sequential
        .try_next_lanes(&document_fixture, 1, &request)
        .expect("restore sequential lanes")
        .expect("eligible lanes");

    // Assert
    assert!(declined.is_none());
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0].id(), "a");
    assert_eq!(
        documents[0].document().payload,
        json!({"qty": 1, "note": null})
    );
    assert_eq!(quantities(&direct), &[1]);
    assert_eq!(quantities(&restricted), &[2]);
    assert_eq!(quantities(&resumed), &[2]);
}

#[test]
fn should_decode_named_rows_into_lanes_page_by_page() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    seed(&midge);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge);
    assert!(source.restrict_to(named(&["f", "a", "gone 1", "gone 2", "c"])));
    let mut pages = Vec::new();

    // Act
    loop {
        let page = source
            .try_next_lanes(&midge, 2, &request)
            .expect("read")
            .expect("proven");
        if page.rows() == 0 {
            break;
        }
        pages.push(quantities(&page).to_vec());
    }

    // Assert
    assert_eq!(pages, [vec![0, 2], vec![5]]);
    drop(source);
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_leave_a_named_row_without_a_lane_proof_to_the_document_reader() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    seed(&midge);
    let unordered = json!({"qty": 9, "note": "unordered"});
    super::put_unordered(&midge, TABLE, "c", &unordered);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge);
    assert!(source.restrict_to(named(&["b", "c", "e"])));

    // Act
    let head = source
        .try_next_lanes(&midge, 10, &request)
        .expect("head")
        .expect("proven head");
    let declined = source
        .try_next_lanes(&midge, 10, &request)
        .expect("decline")
        .is_none();
    let document = source
        .try_next_typed_documents(&midge, 1, &request)
        .expect("document")
        .expect("row table");
    let tail = source
        .try_next_lanes(&midge, 10, &request)
        .expect("tail")
        .expect("proven tail");

    // Assert
    assert_eq!(quantities(&head), [1]);
    assert!(declined);
    assert_eq!(document[0].id(), "c");
    assert_eq!(document[0].document().payload, unordered);
    assert_eq!(quantities(&tail), [4]);
}

#[test]
fn should_still_return_every_row_of_a_column_table() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::ColumnStore);
    seed(&midge);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge);

    // Act
    let restricted = source.restrict_to(named(&["b"]));
    let rows = source
        .next_accounted_rows(&midge, 10, &request)
        .expect("rows");

    // Assert
    assert!(!restricted);
    assert_eq!(rows.len(), 6);
}

#[test]
fn should_not_restrict_a_cursor_that_was_already_read() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    seed(&midge);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge);
    let first = source
        .next_accounted_rows(&midge, 1, &request)
        .expect("first row");

    // Act
    let restricted = source.restrict_to(named(&["a"]));
    let rest = source
        .next_accounted_rows(&midge, 10, &request)
        .expect("remaining rows");

    // Assert
    assert_eq!(first[0].id(), "a");
    assert!(!restricted);
    assert_eq!(rest.len(), 5);
}

#[test]
fn should_stop_between_named_rows_when_the_query_is_canceled() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    seed(&midge);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut documents = cursor(&midge);
    assert!(documents.restrict_to(named(&["a", "b", "c", "d"])));
    let mut lanes = cursor(&midge);
    assert!(lanes.restrict_to(named(&["a", "b", "c", "d"])));

    // Act
    set_query_scan_cancellation_after_entries(Some(2));
    let from_documents = documents.next_accounted_rows(&midge, 10, &request);
    set_query_scan_cancellation_after_entries(Some(2));
    let from_lanes = lanes.try_next_lanes(&midge, 10, &request);
    set_query_scan_cancellation_after_entries(None);

    // Assert
    assert!(matches!(from_documents, Err(CassieError::QueryCanceled)));
    assert!(matches!(from_lanes, Err(CassieError::QueryCanceled)));
    drop((documents, lanes, from_documents, from_lanes));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

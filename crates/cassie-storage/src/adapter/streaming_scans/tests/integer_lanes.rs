//! Integer lanes decoded straight from heap row blobs match the document
//! cursor, stop before any row they cannot prove, and decline without
//! consuming that row.

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{query_scan_control_test_guard, IntegerLanePage, MidgeRowCursor};

use super::{Midge, RowDecode};

const TABLE: &str = "integer_lanes";

fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = ["day", "qty", "note"]
        .iter()
        .map(|name| FieldSchema {
            name: (*name).to_owned(),
            data_type: if *name == "note" {
                DataType::Text
            } else {
                DataType::Int
            },
            nullable: true,
        })
        .collect();
    midge
        .create_collection(TABLE, Schema { fields })
        .expect("heap");
    midge
}

fn put(midge: &Midge, id: &str, document: serde_json::Value) {
    midge
        .put_document(TABLE, Some(id.to_owned()), document)
        .expect("row");
}

fn cursor(midge: &Midge, fields: &[&str]) -> MidgeRowCursor {
    midge
        .open_row_cursor(
            TABLE,
            RowDecode::ProjectedHistorical(fields.iter().map(|f| (*f).to_owned()).collect()),
        )
        .expect("open")
        .expect("cursor")
}

fn lane<'a>(page: &'a IntegerLanePage, field: &str) -> &'a [i64] {
    let index = page
        .fields()
        .iter()
        .position(|name| name == field)
        .expect("selected field");
    &page.lanes()[index]
}

#[test]
fn should_decode_selected_integer_fields_into_lanes_in_key_order() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(&midge, "a", json!({"day": 1, "qty": -5, "note": "x"}));
    put(
        &midge,
        "b",
        json!({"day": i32::MAX, "qty": i32::MIN, "note": "y"}),
    );
    put(&midge, "c", json!({"day": 3, "qty": 0, "note": "z"}));
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["qty", "day"]);

    // Act
    let page = source
        .try_next_integer_lanes(&midge, 10, &request)
        .expect("read")
        .expect("eligible");
    let end = source
        .try_next_integer_lanes(&midge, 10, &request)
        .expect("read end")
        .expect("eligible end");

    // Assert
    assert_eq!(page.rows(), 3);
    assert_eq!(lane(&page, "day"), [1, i64::from(i32::MAX), 3]);
    assert_eq!(lane(&page, "qty"), [-5, i64::from(i32::MIN), 0]);
    assert_eq!(end.rows(), 0);
    drop((page, end, source));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_stop_before_a_null_row_and_leave_it_for_the_document_cursor() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(&midge, "a", json!({"day": 1, "qty": 10, "note": "x"}));
    put(&midge, "b", json!({"day": null, "qty": 20, "note": "y"}));
    put(&midge, "c", json!({"day": 3, "qty": 30, "note": "z"}));
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day", "qty"]);

    // Act
    let head = source
        .try_next_integer_lanes(&midge, 10, &request)
        .expect("head")
        .expect("eligible head");
    let declined = source
        .try_next_integer_lanes(&midge, 10, &request)
        .expect("decline")
        .is_none();
    let null_row = source
        .try_next_typed_documents(&midge, 1, &request)
        .expect("document")
        .expect("typed document");
    let tail = source
        .try_next_integer_lanes(&midge, 10, &request)
        .expect("tail")
        .expect("eligible tail");

    // Assert
    assert_eq!((head.rows(), lane(&head, "day")), (1, &[1][..]));
    assert!(declined);
    assert_eq!(null_row[0].id(), "b");
    assert_eq!(
        null_row[0].document().payload,
        json!({"day": null, "qty": 20})
    );
    assert_eq!((tail.rows(), lane(&tail, "qty")), (1, &[30][..]));
}

#[test]
fn should_decline_selections_that_are_not_all_integer_fields() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(&midge, "a", json!({"day": 1, "qty": 10, "note": "x"}));
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day", "note"]);

    // Act
    let declined = source
        .try_next_integer_lanes(&midge, 10, &request)
        .expect("decline")
        .is_none();
    let document = source
        .try_next_typed_documents(&midge, 10, &request)
        .expect("document")
        .expect("typed document");

    // Assert
    assert!(declined);
    assert_eq!(document.len(), 1);
    assert_eq!(
        document[0].document().payload,
        json!({"day": 1, "note": "x"})
    );
}

#[test]
fn should_bound_a_lane_page_by_the_requested_rows() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    for (id, day) in [("a", 1), ("b", 2), ("c", 3)] {
        put(&midge, id, json!({"day": day, "qty": day, "note": "x"}));
    }
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day"]);

    // Act
    let first = source
        .try_next_integer_lanes(&midge, 2, &request)
        .expect("first")
        .expect("eligible");
    let second = source
        .try_next_integer_lanes(&midge, 2, &request)
        .expect("second")
        .expect("eligible");

    // Assert
    assert_eq!(lane(&first, "day"), [1, 2]);
    assert_eq!(lane(&second, "day"), [3]);
}

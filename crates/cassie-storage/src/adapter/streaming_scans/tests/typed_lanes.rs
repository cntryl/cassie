//! Typed lanes decoded straight from heap row blobs match the document
//! cursor, stop before any row they cannot prove, and decline without
//! consuming that row.

use cassie_core::types::lanes::{LaneValidity, RawLanes};
use cassie_core::types::{DataType, ExtendedType, FieldSchema, Schema, Value};
use serde_json::json;

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{AccountedDocument, LanePage, MidgeRowCursor};
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;

use super::{Midge, RowDecode};

const TABLE: &str = "typed_lanes";

fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = [
        ("day", DataType::Int),
        ("qty", DataType::Int),
        ("note", DataType::Text),
        ("flag", DataType::Boolean),
        ("born", DataType::Date),
        ("total", DataType::BigInt),
        ("price", DataType::Float),
        ("extra", DataType::Jsonb),
    ]
    .into_iter()
    .map(|(name, data_type)| FieldSchema {
        name: name.to_owned(),
        data_type,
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

fn raw<'a>(page: &'a LanePage, field: &str) -> &'a RawLanes {
    let index = page
        .fields()
        .iter()
        .position(|name| name == field)
        .expect("selected field");
    &page.lanes()[index]
}

fn lane<'a>(page: &'a LanePage, field: &str) -> &'a [i64] {
    match raw(page, field) {
        RawLanes::I64 {
            values,
            validity: LaneValidity::AllValid,
        } => values,
        other => panic!("not a NULL-free integer lane: {other:?}"),
    }
}

fn is_valid(validity: &LaneValidity, lane: usize) -> bool {
    match validity {
        LaneValidity::AllValid => true,
        LaneValidity::Flags(flags) => flags[lane],
        LaneValidity::Words(words) => words[lane / 64] & (1 << (lane % 64)) != 0,
    }
}

/// The JSON value a lane holds, as the document cursor would show it.
fn lane_json(lanes: &RawLanes, lane: usize) -> serde_json::Value {
    match lanes {
        RawLanes::I64 { values, validity } if is_valid(validity, lane) => json!(values[lane]),
        RawLanes::Bool { values, validity } if is_valid(validity, lane) => json!(values[lane] == 1),
        RawLanes::Utf8 {
            bytes,
            offsets,
            validity,
        } if is_valid(validity, lane) => json!(&bytes[offsets[lane]..offsets[lane + 1]]),
        RawLanes::F64 { values, validity } if is_valid(validity, lane) => json!(values[lane]),
        RawLanes::Values(values) => match &values[lane] {
            Value::Typed(value) => value.to_json(),
            Value::Null => json!(null),
            other => panic!("not a typed value: {other:?}"),
        },
        _ => serde_json::Value::Null,
    }
}

#[test]
fn should_decode_selected_integer_fields_into_lanes_in_key_order() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    for (id, day, qty) in [("a", 1, -5), ("b", i32::MAX, i32::MIN), ("c", 3, 0)] {
        put(
            &midge,
            id,
            json!({"day": day, "qty": qty, "note": "x", "flag": true, "born": "2025-01-01", "total": 0, "price": 1.0}),
        );
    }
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["qty", "day"]);

    // Act
    let page = source
        .try_next_lanes(&midge, 10, &request)
        .expect("read")
        .expect("eligible");
    let end = source
        .try_next_lanes(&midge, 10, &request)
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
fn should_decode_every_nullable_lane_carrier_like_the_document_cursor() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    let rows = [
        (
            "a",
            json!({"day": 1, "qty": 10, "note": "x\u{e9}", "flag": true, "born": "2025-07-01", "total": i64::MAX, "price": 1.5}),
        ),
        (
            "b",
            json!({"day": null, "qty": 20, "note": null, "flag": false, "born": null, "total": null, "price": null}),
        ),
        (
            "c",
            json!({"day": 3, "qty": 30, "note": "", "flag": null, "born": "1999-12-31", "total": i64::MIN, "price": 0.0}),
        ),
    ];
    for (id, row) in &rows {
        put(&midge, id, row.clone());
    }
    let selected = ["day", "note", "flag", "born", "total", "price"];
    let owner = TestRequest::default();
    let request = owner.context();
    let mut documents = cursor(&midge, &selected);
    let expected = documents
        .try_next_typed_documents(&midge, 10, &request)
        .expect("documents")
        .expect("typed documents")
        .iter()
        .map(|row| row.document().payload.clone())
        .collect::<Vec<_>>();
    let mut source = cursor(&midge, &selected);

    // Act
    let page = source
        .try_next_lanes(&midge, 10, &request)
        .expect("read")
        .expect("eligible");

    // Assert
    assert_eq!(page.rows(), 3);
    for (lane, document) in expected.iter().enumerate() {
        for field in selected {
            assert_eq!(
                lane_json(raw(&page, field), lane),
                document[field],
                "{field}, lane {lane}"
            );
        }
    }
    drop((page, source, documents, expected));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_leave_a_row_with_an_unordered_directory_to_the_document_cursor() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(
        &midge,
        "a",
        json!({"day": 1, "qty": 10, "note": "x", "flag": true, "born": "2025-01-01", "total": 1, "price": 1.0}),
    );
    super::put_unordered(&midge, TABLE, "b", &json!({"day": 2, "qty": 20}));
    put(
        &midge,
        "c",
        json!({"day": 3, "qty": 30, "note": "z", "flag": true, "born": "2025-01-03", "total": 3, "price": 3.0}),
    );
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day", "qty"]);

    // Act
    let head = source
        .try_next_lanes(&midge, 10, &request)
        .expect("head")
        .expect("eligible head");
    let declined = source
        .try_next_lanes(&midge, 10, &request)
        .expect("decline")
        .is_none();
    let partial_row = source
        .try_next_typed_documents(&midge, 1, &request)
        .expect("document")
        .expect("typed document");
    let tail = source
        .try_next_lanes(&midge, 10, &request)
        .expect("tail")
        .expect("eligible tail");

    // Assert
    assert_eq!((head.rows(), lane(&head, "day")), (1, &[1][..]));
    assert!(declined);
    assert_eq!(partial_row[0].id(), "b");
    assert_eq!(
        partial_row[0].document().payload,
        json!({"day": 2, "qty": 20})
    );
    assert_eq!((tail.rows(), lane(&tail, "qty")), (1, &[30][..]));
}

/// Refs #1870.
#[test]
fn should_leave_invalid_unselected_field_bounds_to_the_document_cursor() {
    use crate::adapter::{CassieError, StorageFamily};
    use crate::StorageCodecError;

    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(&midge, "a", json!({"day": 1, "qty": 10, "note": "valid"}));
    put(&midge, "c", json!({"day": 3, "qty": 30, "note": "next"}));
    let schema = midge.row_schema(TABLE).expect("row schema");
    let mut damaged = crate::row_blob::encode_row(
        &schema,
        &json!({"day": 2, "qty": 20, "note": "outside the projection"}),
    )
    .expect("encode row");
    let bitmap_bytes = schema.fields.len().div_ceil(8);
    // Magic, format byte, schema version, highest field ID, bitmap length,
    // presence and NULL bitmaps, then directory count.
    let directory = 4 + 1 + 4 + 4 + 4 + 2 * bitmap_bytes + 4;
    // The third entry is the unread note field. Its length follows the ID,
    // type tag and offset.
    let note_length = directory + 2 * 13 + 4 + 1 + 4;
    damaged[note_length..note_length + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "b"),
            &damaged,
        )
        .expect("store invalid row");
    let owner = TestRequest::default();
    let request = owner.context();
    let mut documents = cursor(&midge, &["day", "qty"]);
    let mut lanes = cursor(&midge, &["day", "qty"]);
    let mut scalar = cursor(&midge, &["day"]);

    // Act
    let documented = documents
        .try_next_typed_documents(&midge, 1, &request)
        .expect("read valid document")
        .expect("document page");
    let direct_error = documents.try_next_typed_documents(&midge, 1, &request);
    let prefix = lanes
        .try_next_lanes(&midge, 2, &request)
        .expect("read valid lane prefix")
        .expect("lane page");
    let declined = lanes
        .try_next_lanes(&midge, 1, &request)
        .expect("leave invalid row for fallback");
    let fallback_error = lanes.try_next_typed_documents(&midge, 1, &request);
    let scalar_prefix = scalar
        .try_next_lanes(&midge, 3, &request)
        .expect("scalar read")
        .expect("valid prefix");
    let scalar_decline = scalar.try_next_lanes(&midge, 1, &request);
    let scalar_error = scalar.try_next_typed_documents(&midge, 1, &request);

    // Assert
    assert_eq!(documented[0].id(), "a");
    assert_eq!(
        documented[0].document().payload,
        json!({"day": 1, "qty": 10})
    );
    assert_eq!(prefix.rows(), 1);
    assert_eq!(lane(&prefix, "day"), [1]);
    assert_eq!(lane(&prefix, "qty"), [10]);
    assert!(declined.is_none());
    assert_eq!(scalar_prefix.rows(), 1);
    assert_eq!(lane(&scalar_prefix, "day"), [1]);
    assert!(scalar_decline
        .expect("decline malformed scalar row")
        .is_none());
    for error in [direct_error, fallback_error, scalar_error] {
        let Err(CassieError::Codec(StorageCodecError::InvalidEncoding(message))) = error else {
            panic!("document cursor must surface the malformed row's codec error");
        };
        assert_eq!(message, "invalid row blob field bounds");
    }
    drop((prefix, scalar_prefix, scalar, documented, lanes, documents));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_decline_selections_with_a_field_that_has_no_lane_carrier() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(
        &midge,
        "a",
        json!({"day": 1, "qty": 10, "note": "x", "flag": true, "born": "2025-01-01", "total": 1, "price": 2.5, "extra": {"k": 1}}),
    );
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day", "extra"]);

    // Act
    let declined = source
        .try_next_lanes(&midge, 10, &request)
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
        json!({"day": 1, "extra": {"k": 1}})
    );
}

/// Refs #1870
#[test]
fn should_match_typed_document_pages_at_the_same_cursor_demand() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    midge.configure_lane_cache_budget(0);
    put(&midge, "a", json!({"day": i32::MIN, "total": 7}));
    put(&midge, "b", json!({"day": 0, "total": null}));
    put(&midge, "c", json!({"day": i32::MAX, "total": -7}));
    let owner = TestRequest::default();
    let request = owner.context();
    let selected = ["day", "total"];
    let mut documents = cursor(&midge, &selected);
    let mut lanes = cursor(&midge, &selected);

    // Act
    let pages = [(); 3].map(|()| {
        let document_page = documents
            .try_next_typed_documents(&midge, 2, &request)
            .expect("documents")
            .expect("eligible documents");
        let lane_page = lanes
            .try_next_lanes(&midge, 2, &request)
            .expect("lanes")
            .expect("eligible lanes");
        (document_page, lane_page)
    });

    // Assert
    assert_eq!(
        pages.each_ref().map(|(documents, _)| documents.len()),
        [2, 1, 0]
    );
    assert_eq!(pages.each_ref().map(|(_, lanes)| lanes.rows()), [2, 1, 0]);
    assert_eq!(pages[0].0[0].id(), "a");
    assert_eq!(pages[0].0[1].id(), "b");
    assert_eq!(pages[1].0[0].id(), "c");
    assert_eq!(
        pages[0].0[1].document().payload.get("total"),
        Some(&json!(null))
    );
    for (documents, lanes) in &pages {
        for (index, document) in documents.iter().enumerate() {
            for name in selected {
                assert_eq!(
                    Some(&lane_json(raw(lanes, name), index)),
                    document.document().payload.get(name)
                );
            }
        }
    }
}

#[test]
fn should_bound_a_lane_page_by_the_requested_rows() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    for (id, day) in [("a", 1), ("b", 2), ("c", 3)] {
        put(
            &midge,
            id,
            json!({"day": day, "qty": day, "note": "x", "flag": true, "born": "2025-01-01", "total": day, "price": 1.0}),
        );
    }
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day"]);

    // Act
    let first = source
        .try_next_lanes(&midge, 2, &request)
        .expect("first")
        .expect("eligible");
    let second = source
        .try_next_lanes(&midge, 2, &request)
        .expect("second")
        .expect("eligible");

    // Assert
    assert_eq!(lane(&first, "day"), [1, 2]);
    assert_eq!(lane(&second, "day"), [3]);
}

#[test]
fn should_share_one_field_name_list_across_the_pages_of_a_cursor() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    for (id, day) in [("a", 1), ("b", 2), ("c", 3)] {
        put(
            &midge,
            id,
            json!({"day": day, "qty": day, "note": "x", "flag": true, "born": "2025-01-01", "total": day, "price": 1.0}),
        );
    }
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["qty", "day"]);

    // Act
    let first = source
        .try_next_lanes(&midge, 2, &request)
        .expect("first")
        .expect("eligible");
    let second = source
        .try_next_lanes(&midge, 2, &request)
        .expect("second")
        .expect("eligible");

    // Assert
    assert_eq!(first.fields(), ["day", "qty"]);
    assert!(std::sync::Arc::ptr_eq(
        first.shared_fields(),
        second.shared_fields()
    ));
    assert_eq!(lane(&second, "qty"), [3]);
}

#[test]
fn should_drop_the_null_of_a_row_left_for_the_document_cursor() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    put(
        &midge,
        "a",
        json!({"day": 1, "qty": 10, "note": "x", "flag": true, "born": "2025-01-01", "total": 1, "price": 1.0}),
    );
    super::put_unordered(&midge, TABLE, "b", &json!({"day": null, "qty": 20}));
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = cursor(&midge, &["day", "qty"]);

    // Act
    let head = source
        .try_next_lanes(&midge, 10, &request)
        .expect("head")
        .expect("eligible head");
    let partial_row = source
        .try_next_typed_documents(&midge, 1, &request)
        .expect("document")
        .expect("typed document");

    // Assert
    assert_eq!((head.rows(), lane(&head, "day")), (1, &[1][..]));
    assert_eq!(lane(&head, "qty"), [10]);
    assert_eq!(partial_row[0].id(), "b");
}

/// Rows of four schema versions, one of them without most of its columns.
fn table_with_history() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let field = |name: &str, data_type: DataType| FieldSchema {
        name: name.to_owned(),
        data_type,
        nullable: true,
    };
    let numeric = ExtendedType::from_sql_name("numeric").expect("numeric");
    let real = ExtendedType::from_sql_name("real").expect("real");
    let instant = ExtendedType::from_sql_name("timestamptz").expect("timestamptz");
    let fields = vec![
        field("n", DataType::Extended(numeric)),
        field("gone", DataType::Text),
        field("r", DataType::Extended(real)),
        field("at", DataType::Extended(instant)),
        field("code", DataType::Varchar { length: Some(4) }),
        field("key", DataType::Uuid),
        field("clock", DataType::Time),
        field("local", DataType::Timestamp),
        field("f", DataType::Float),
    ];
    midge
        .create_collection(TABLE, Schema { fields })
        .expect("table");
    let key = "0f8fad5b-d9cb-469f-a165-70867728950e";
    let full = json!({"n": "1.50", "gone": "x", "r": 0.1, "at": "2026-01-01 00:00:00.000001+00",
        "code": "ab", "key": key, "clock": "23:59:59.5", "local": "2026-12-31 01:02:03", "f": -0.5});
    let nulls = json!({"n": null, "gone": null, "r": null, "at": null, "code": null, "key": null,
        "clock": null, "local": null, "f": null});
    put(&midge, "a", full);
    put(&midge, "b", nulls);
    midge
        .alter_collection_drop_column(TABLE, "gone")
        .expect("drop");
    put(&midge, "c", json!({"n": "-7", "code": "cd", "f": 2.0}));
    midge
        .alter_collection_rename_column(TABLE, "code", "label")
        .expect("rename");
    put(
        &midge,
        "d",
        json!({"n": "0.000", "label": "ef", "key": key}),
    );
    midge
        .alter_collection_add_column(TABLE, field("late", DataType::BigInt))
        .expect("add");
    put(
        &midge,
        "e",
        json!({"n": "12345678901234567890.5", "label": "", "late": 5}),
    );
    midge
}

/// Refs #1870.
#[test]
fn should_decode_rows_of_every_schema_version_like_the_document_cursor() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = table_with_history();
    let selected = [
        "n", "r", "at", "label", "key", "clock", "local", "f", "late",
    ];
    let owner = TestRequest::default();
    let request = owner.context();
    let documents = cursor(&midge, &selected)
        .try_next_typed_documents(&midge, 10, &request)
        .expect("documents")
        .expect("typed documents");

    // Act
    let page = cursor(&midge, &selected)
        .try_next_lanes(&midge, 10, &request)
        .expect("read")
        .expect("eligible");

    // Assert
    assert_eq!((page.rows(), documents.len()), (5, 5));
    let ids = documents
        .iter()
        .map(AccountedDocument::id)
        .collect::<Vec<_>>();
    assert_eq!(ids, ["a", "b", "c", "d", "e"]);
    assert_eq!(documents[1].document().payload.get("r"), Some(&json!(null)));
    assert!(documents[2].document().payload.get("r").is_none());
    assert!(documents[0].document().payload.get("late").is_none());
    assert_eq!(documents[0].document().payload["label"], "ab");
    assert_eq!(documents[2].document().payload["label"], "cd");
    assert_eq!(documents[4].document().payload["late"], 5);
    for (lane, row) in documents.iter().enumerate() {
        let document = &row.document().payload;
        for field in selected {
            assert_eq!(
                lane_json(raw(&page, field), lane),
                document.get(field).cloned().unwrap_or_default(),
                "{field}, lane {lane}"
            );
        }
    }
    drop((page, documents));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

/// Refs #1870.
#[test]
fn should_reject_malformed_directories_before_publishing_lanes() {
    use crate::adapter::{CassieError, StorageFamily};
    use crate::StorageCodecError;

    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    let schema = midge.row_schema(TABLE).expect("row schema");
    let raw = crate::row_blob::encode_row(
        &schema,
        &json!({"day": 2, "qty": 20, "note": "outside the projection"}),
    )
    .expect("encode row");
    let directory = 4 + 1 + 4 + 4 + 4 + 2 * schema.fields.len().div_ceil(8) + 4;
    let mut duplicate = raw.clone();
    duplicate.copy_within(directory..directory + 4, directory + 2 * 13);
    let mut trailing = raw;
    trailing.push(0);
    let owner = TestRequest::default();
    let request = owner.context();

    // Act
    for damaged in [duplicate, trailing] {
        midge
            .raw_put(
                StorageFamily::Data,
                &Midge::row_key(schema.relation_id, "a"),
                &damaged,
            )
            .expect("store invalid row");
        let mut documents = cursor(&midge, &["day", "qty"]);
        let mut lanes = cursor(&midge, &["day", "qty"]);
        let direct = documents.try_next_typed_documents(&midge, 1, &request);
        let page = lanes.try_next_lanes(&midge, 1, &request);
        let fallback = lanes.try_next_typed_documents(&midge, 1, &request);

        // Assert
        assert!(page.expect("leave invalid row for fallback").is_none());
        let Err(CassieError::Codec(StorageCodecError::InvalidEncoding(expected))) = direct else {
            panic!("document reader must reject malformed framing");
        };
        let Err(CassieError::Codec(StorageCodecError::InvalidEncoding(actual))) = fallback else {
            panic!("fallback must reject the same row");
        };
        assert_eq!(actual, expected);
    }
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

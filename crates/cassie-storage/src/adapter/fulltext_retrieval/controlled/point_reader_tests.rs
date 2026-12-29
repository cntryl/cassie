//! Typed point reads return what the document read returns, as lane values.
use std::collections::HashSet;
use std::sync::Arc;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::{PointRow, ProvenValue, RelationPointReader, POINT_PLANS};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{CassieError, Midge, StorageFamily};

fn take_plans() -> usize {
    POINT_PLANS.with(std::cell::Cell::take)
}

const TABLE: &str = "typed_point_reads";

fn fixture(fields: &[(&str, DataType)]) -> Arc<Midge> {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = fields
        .iter()
        .map(|(name, data_type)| FieldSchema {
            name: (*name).to_owned(),
            data_type: data_type.clone(),
            nullable: true,
        })
        .collect();
    midge
        .create_collection(TABLE, Schema { fields })
        .expect("heap");
    Arc::new(midge)
}

fn put(midge: &Midge, id: &str, document: serde_json::Value) {
    midge
        .put_document(TABLE, Some(id.to_owned()), document)
        .expect("row");
}

fn reader(midge: &Arc<Midge>, projection: Option<&[&str]>) -> RelationPointReader {
    let projection = projection.map(|fields| {
        fields
            .iter()
            .map(|field| (*field).to_owned())
            .collect::<HashSet<_>>()
    });
    midge
        .open_relation_point_reader(TABLE, projection)
        .expect("reader")
}

/// The proven value a document field stands for.
fn proven(value: &serde_json::Value) -> ProvenValue {
    match value {
        serde_json::Value::Null => ProvenValue::Null,
        serde_json::Value::Bool(value) => ProvenValue::Boolean(*value),
        serde_json::Value::String(value) => ProvenValue::Text(value.clone()),
        number => ProvenValue::Integer(number.as_i64().expect("integer")),
    }
}

#[test]
fn should_read_proven_rows_as_the_lane_values_of_their_document() {
    // Arrange
    let midge = fixture(&[
        ("day", DataType::Int),
        ("note", DataType::Text),
        ("flag", DataType::Boolean),
        ("born", DataType::Date),
        ("total", DataType::BigInt),
    ]);
    put(
        &midge,
        "a",
        json!({"day": 3, "note": "alpha", "flag": true, "born": "2025-07-01", "total": -9}),
    );
    put(
        &midge,
        "b",
        json!({"day": null, "note": null, "flag": false, "born": null, "total": 12}),
    );
    let reader = reader(&midge, None);
    let owner = TestRequest::default();
    let request = owner.context();
    for id in ["a", "b"] {
        let (document, _document_memory) = reader
            .read(id, &request)
            .expect("document read")
            .expect("document")
            .into_parts();
        let held = owner.current_query_memory_bytes();

        // Act
        let read = reader.read_typed(id, &request).expect("typed read");

        // Assert
        let Some(PointRow::Proven {
            names,
            values,
            memory: _memory,
        }) = read
        else {
            panic!("row {id} is proven");
        };
        assert_eq!(Some(&names), reader.proven_names());
        let expected = names
            .iter()
            .map(|name| proven(&document.payload[name.as_str()]))
            .collect::<Vec<_>>();
        assert_eq!(values, expected);
        assert_eq!(owner.current_query_memory_bytes(), 2 * held);
    }
    assert_eq!(
        reader
            .read_typed("missing", &request)
            .expect("absent")
            .map(|_| ()),
        None
    );
}

#[test]
fn should_read_documents_when_a_reader_cannot_prove_whole_rows() {
    // Arrange
    let midge = fixture(&[("day", DataType::Int), ("price", DataType::Float)]);
    put(&midge, "a", json!({"day": 3, "price": 1.5}));
    let whole = reader(&midge, None);
    let projected = reader(&midge, Some(&["day"]));
    let owner = TestRequest::default();
    let request = owner.context();
    let expected = whole
        .read("a", &request)
        .expect("document read")
        .expect("document")
        .into_parts()
        .0;

    // Act
    let read = whole.read_typed("a", &request).expect("typed read");

    // Assert
    assert_eq!(
        (whole.proven_names(), projected.proven_names()),
        (None, None)
    );
    let Some(PointRow::Document(document)) = read else {
        panic!("an unproven reader returns documents");
    };
    let document = document.into_parts().0;
    assert_eq!(
        (document.id, document.payload),
        (expected.id, expected.payload)
    );
}

/// Refs #1864
#[test]
fn should_avoid_document_planning_for_proven_point_reads() {
    // Arrange
    let midge = fixture(&[("day", DataType::Int)]);
    put(&midge, "a", json!({"day": 4}));
    let owner = TestRequest::default();
    take_plans();

    // Act
    let reader = reader(&midge, None);
    let first = reader.read_typed("a", &owner.context()).unwrap();
    let missing = reader.read("absent", &owner.context()).unwrap();
    let second = reader.read_typed("a", &owner.context()).unwrap();
    let plans = take_plans();

    // Assert
    assert!(matches!(first, Some(PointRow::Proven { .. })));
    assert!(missing.is_none());
    assert!(matches!(second, Some(PointRow::Proven { .. })));
    assert_eq!(plans, 0);
    drop((first, second));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_share_the_first_document_plan_across_both_point_read_methods() {
    // Arrange
    let midge = fixture(&[("day", DataType::Int), ("note", DataType::Text)]);
    put(&midge, "complete", json!({"day": 4, "note": "full"}));
    let schema = midge.row_schema(TABLE).unwrap();
    let sparse = crate::row_blob::encode_row(&schema, &json!({"day": 5})).unwrap();
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "sparse"),
            &sparse,
        )
        .unwrap();
    let owner = TestRequest::default();
    let controls = owner.context();
    take_plans();
    let reader = reader(&midge, None);

    // Act
    let first = reader.read_typed("complete", &controls).unwrap();
    let before = take_plans();
    let sparse = reader.read_typed("sparse", &controls).unwrap();
    let after = take_plans();
    let reread = reader
        .read("sparse", &controls)
        .unwrap()
        .unwrap()
        .into_parts()
        .0;
    let complete = reader.read_typed("complete", &controls).unwrap();

    // Assert
    assert!(matches!(first, Some(PointRow::Proven { .. })));
    let Some(PointRow::Document(document)) = sparse else {
        panic!("incomplete frame must use the document path");
    };
    assert_eq!(document.into_parts().0.payload, json!({"day": 5}));
    assert_eq!(reread.payload, json!({"day": 5}));
    assert!(matches!(complete, Some(PointRow::Proven { .. })));
    assert_eq!((before, after, take_plans()), (0, 1, 0));
    drop((first, complete));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_defer_projected_planning_until_a_point_read_has_admitted_its_row() {
    // Arrange
    let midge = fixture(&[("old", DataType::Int), ("note", DataType::Text)]);
    put(&midge, "a", json!({"old": 7, "note": "ignored"}));
    midge
        .alter_collection_rename_column(TABLE, "old", "day")
        .expect("rename");
    let projection = Some(&["day", "old"][..]);
    let reference = reader(&midge, projection);
    let owner = TestRequest::default();
    let (document, memory) = reference
        .read("a", &owner.context())
        .unwrap()
        .unwrap()
        .into_parts();
    let charge = memory.bytes();
    drop(memory);
    let short = TestRequest::with_budget(charge - 1);
    let exact = TestRequest::with_budget(charge);
    let canceled = TestRequest::default();
    canceled.cancel();
    take_plans();

    // Act
    let reader = reader(&midge, projection);
    let interrupted = reader.read("a", &canceled.context());
    let refused = reader.read_typed("a", &short.context());
    let before = take_plans();
    let admitted = reader.read("a", &exact.context()).unwrap().unwrap();
    let after = take_plans();
    let (projected, memory) = admitted.into_parts();
    drop(memory);
    let other = reader.read_typed("a", &exact.context()).unwrap();

    // Assert
    assert!(matches!(interrupted, Err(CassieError::QueryCanceled)));
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(projected.payload, json!({"day": 7}));
    assert_eq!(projected.payload, document.payload);
    let Some(PointRow::Document(other)) = other else {
        panic!("projected document")
    };
    assert_eq!(other.into_parts().0.payload, projected.payload);
    assert_eq!((before, after, take_plans()), (0, 1, 0));
    assert_eq!(short.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), 0);
}

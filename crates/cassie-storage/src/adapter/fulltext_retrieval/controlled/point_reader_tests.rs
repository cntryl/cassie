//! Typed point reads return what the document read returns, as lane values.
use std::collections::HashSet;
use std::sync::Arc;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::{PointRow, ProvenValue, RelationPointReader};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::Midge;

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

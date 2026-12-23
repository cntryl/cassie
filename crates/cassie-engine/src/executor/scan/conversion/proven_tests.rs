//! A proven row builds what the whole-row document builds, reservation included.
use super::*;
use crate::config::CassieRuntimeLimits;
use cassie_catalog::FieldMeta;
use cassie_storage::adapter::{DocumentRef, ProvenValue as StorageProvenValue};
use serde_json::json;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), std::time::Instant::now())
}

fn schema(fields: &[(&str, DataType)]) -> CollectionSchema {
    CollectionSchema {
        collection: "proven_rows".to_owned(),
        fields: fields
            .iter()
            .map(|(name, data_type)| {
                FieldMeta::declared((*name).to_owned(), data_type.clone(), false, None)
            })
            .collect(),
    }
}

fn plain_schema() -> CollectionSchema {
    schema(&[
        ("account_id", DataType::BigInt),
        ("label", DataType::Text),
        ("posted_on", DataType::Date),
        ("is_cash", DataType::Boolean),
        ("units", DataType::Int),
    ])
}

/// Stored in a different order from the schema, as a row blob may be.
fn stored_names() -> Vec<String> {
    ["label", "account_id", "units", "posted_on", "is_cash"]
        .map(str::to_owned)
        .to_vec()
}

fn resolve_layout(names: &[String], schema: &CollectionSchema) -> Option<ProvenLayout> {
    ProvenLayout::resolve(
        names,
        schema
            .fields
            .iter()
            .map(|field| (field.name.as_str(), &field.data_type)),
    )
}

#[test]
fn should_build_the_full_document_row_with_its_reservation() {
    // Arrange
    let controls = controls();
    let schema = plain_schema();
    let names = stored_names();
    let rows = [
        (
            vec![
                StorageProvenValue::Text("Checking".to_owned()),
                StorageProvenValue::Integer(1000),
                StorageProvenValue::Integer(-7),
                StorageProvenValue::Text("2025-07-01".to_owned()),
                StorageProvenValue::Boolean(true),
            ],
            json!({"label": "Checking", "account_id": 1000, "units": -7, "posted_on": "2025-07-01", "is_cash": true}),
        ),
        (
            vec![
                StorageProvenValue::Null,
                StorageProvenValue::Integer(i64::MAX),
                StorageProvenValue::Null,
                StorageProvenValue::Text("not a date".to_owned()),
                StorageProvenValue::Boolean(false),
            ],
            json!({"label": null, "account_id": i64::MAX, "units": null, "posted_on": "not a date", "is_cash": false}),
        ),
    ];
    let layout = resolve_layout(&names, &schema).expect("plain layout");
    let template = RowTemplate::whole(Some(&schema));
    for (values, payload) in rows {
        let document = DocumentRef {
            id: "row-17".to_owned(),
            payload,
        };
        let (expected_memory, expected) =
            super::super::own_document(&document, &template, &controls).expect("document row");
        let expected_bytes = expected_memory.bytes();
        drop(expected_memory);

        // Act
        let (memory, row) =
            own_proven_document("row-17", values, &layout, (&schema, &template), &controls)
                .expect("proven row");

        // Assert
        assert_eq!(row.entries(), expected.entries());
        assert_eq!(row.data_types(), expected.data_types());
        assert_eq!(memory.bytes(), expected_bytes);
    }
}

#[test]
fn should_refuse_a_layout_unless_stored_fields_are_the_plain_schema_fields() {
    // Arrange
    let names = stored_names();
    let fewer = schema(&[("account_id", DataType::BigInt), ("label", DataType::Text)]);
    let renamed = schema(&[
        ("account_id", DataType::BigInt),
        ("title", DataType::Text),
        ("posted_on", DataType::Date),
        ("is_cash", DataType::Boolean),
        ("units", DataType::Int),
    ]);
    let floating = schema(&[
        ("account_id", DataType::BigInt),
        ("label", DataType::Text),
        ("posted_on", DataType::Date),
        ("is_cash", DataType::Boolean),
        ("units", DataType::Float),
    ]);

    // Act
    let refused = [&fewer, &renamed, &floating].map(|schema| resolve_layout(&names, schema));
    let accepted = resolve_layout(&names, &plain_schema()).expect("plain layout");

    // Assert
    assert_eq!(refused, [None, None, None]);
    let lanes = (0..5).map(|field| accepted.lane(field)).collect::<Vec<_>>();
    assert_eq!(lanes, [1, 0, 3, 4, 2]);
}

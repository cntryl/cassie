//! A proven row builds what the whole-row document builds, reservation included.
use super::*;
use crate::config::CassieRuntimeLimits;
use cassie_catalog::FieldMeta;
use cassie_storage::adapter::DocumentRef;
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

#[test]
fn should_build_the_full_document_row_with_its_reservation() {
    // Arrange
    let controls = controls();
    let schema = plain_schema();
    let names = stored_names();
    let rows = [
        (
            vec![
                ProvenValue::Text("Checking".to_owned()),
                ProvenValue::Integer(1000),
                ProvenValue::Integer(-7),
                ProvenValue::Text("2025-07-01".to_owned()),
                ProvenValue::Boolean(true),
            ],
            json!({"label": "Checking", "account_id": 1000, "units": -7, "posted_on": "2025-07-01", "is_cash": true}),
        ),
        (
            vec![
                ProvenValue::Null,
                ProvenValue::Integer(i64::MAX),
                ProvenValue::Null,
                ProvenValue::Text("not a date".to_owned()),
                ProvenValue::Boolean(false),
            ],
            json!({"label": null, "account_id": i64::MAX, "units": null, "posted_on": "not a date", "is_cash": false}),
        ),
    ];
    let layout = ProvenLayout::resolve(&names, &schema).expect("plain layout");
    for (values, payload) in rows {
        let document = DocumentRef {
            id: "row-17".to_owned(),
            payload,
        };
        let (expected_memory, expected) =
            super::super::own_full_document(&document, Some(&schema), &controls)
                .expect("document row");
        let expected_bytes = expected_memory.bytes();
        drop(expected_memory);

        // Act
        let (memory, row) =
            own_proven_document("row-17", values, &layout, &schema, &controls).expect("proven row");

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
    let refused = [fewer, renamed, floating].map(|schema| ProvenLayout::resolve(&names, &schema));
    let accepted = ProvenLayout::resolve(&names, &plain_schema());

    // Assert
    assert_eq!(refused, [None, None, None]);
    assert_eq!(
        accepted,
        Some(ProvenLayout {
            lanes: vec![1, 0, 3, 4, 2]
        })
    );
}

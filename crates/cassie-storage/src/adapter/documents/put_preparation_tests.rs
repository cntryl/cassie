use super::encode_prepared_row_blob;
use cassie_core::types::{DataType, FieldSchema, Schema};

#[test]
fn should_not_build_a_row_blob_for_a_column_authoritative_put() {
    // Arrange
    let schema = crate::row_blob::RowSchema::from_schema(&Schema {
        fields: vec![FieldSchema {
            name: "body".to_owned(),
            data_type: DataType::Text,
            nullable: false,
        }],
    });
    let payload = serde_json::json!({"body": "column"});

    // Act
    let prepared = encode_prepared_row_blob(&schema, &payload, true).expect("prepare put");

    // Assert
    assert!(prepared.is_none());
}

#[test]
fn should_build_a_row_blob_for_a_row_authoritative_put() {
    // Arrange
    let schema = crate::row_blob::RowSchema::from_schema(&Schema {
        fields: vec![FieldSchema {
            name: "body".to_owned(),
            data_type: DataType::Text,
            nullable: false,
        }],
    });
    let payload = serde_json::json!({"body": "row"});

    // Act
    let prepared = encode_prepared_row_blob(&schema, &payload, false).expect("prepare put");

    // Assert
    assert!(prepared.is_some_and(|blob| !blob.is_empty()));
}

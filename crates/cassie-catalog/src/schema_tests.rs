use super::{CollectionSchema, FieldMeta};
use cassie_core::types::DataType;

#[test]
fn should_shadow_row_identity_only_when_the_schema_declares_id() {
    // Arrange
    let mut schema = CollectionSchema::new("items");

    // Act
    let before = schema.declares_id();
    schema
        .fields
        .push(FieldMeta::declared("id".into(), DataType::Int, false, None));

    // Assert
    assert!(!before);
    assert!(schema.declares_id());
    assert_eq!(schema.field("id").unwrap().data_type, DataType::Int);
}

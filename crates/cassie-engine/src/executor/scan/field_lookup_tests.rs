use super::field_data_type;
use crate::types::DataType;
use cassie_catalog::{CollectionSchema, FieldMeta};

fn general<'a>(schema: &'a CollectionSchema, field: &str) -> Option<&'a DataType> {
    let reference = crate::sql::ColumnIdentifierPath::parse(field).ok()?;
    schema
        .fields
        .iter()
        .find(|entry| reference.matches_field_name(&entry.name))
        .map(|entry| &entry.data_type)
}

#[test]
fn should_resolve_every_reference_like_the_general_matcher() {
    // Arrange
    let names = [
        ("Category", DataType::Text),
        ("category", DataType::Int),
        ("select", DataType::Boolean),
        ("a.b", DataType::Float),
        ("net_cents", DataType::BigInt),
        ("with space", DataType::Text),
        ("x1", DataType::Int),
    ];
    let mut schema = CollectionSchema::new("t");
    schema.fields = names
        .iter()
        .map(|(name, data_type)| {
            FieldMeta::declared((*name).to_owned(), data_type.clone(), false, None)
        })
        .collect();
    let references = [
        "category",
        "p.category",
        "Category",
        "\"Category\"",
        "CATEGORY",
        "select",
        "s.select",
        "a.b",
        "\"a.b\"",
        "net_cents",
        "s.net_cents",
        "x.y.net_cents",
        "with space",
        "\"with space\"",
        "x1",
        "1x",
        "",
        "_",
        "missing",
        "s.",
        ".x",
    ];

    // Act
    let mismatches = references
        .iter()
        .filter(|reference| {
            field_data_type(Some(&schema), reference) != general(&schema, reference)
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(mismatches.is_empty(), "differs for {mismatches:?}");
}

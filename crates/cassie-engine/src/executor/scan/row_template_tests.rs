use super::*;
use cassie_catalog::FieldMeta;
use serde_json::json;

fn schema(fields: &[(&str, DataType)]) -> CollectionSchema {
    CollectionSchema {
        collection: "templates".to_owned(),
        fields: fields
            .iter()
            .map(|(name, data_type)| {
                FieldMeta::declared((*name).to_owned(), data_type.clone(), false, None)
            })
            .collect(),
    }
}

/// What the row owns itself, by its actual buffers.
fn owned_bytes(row: &BatchRow) -> usize {
    size_of::<BatchRow>() + row.owned_body_bytes().expect("row body")
}

#[test]
fn should_share_one_copy_of_each_name_between_rows() {
    // Arrange
    let template = RowTemplate::whole(Some(&schema(&[
        ("title", DataType::Text),
        ("size", DataType::BigInt),
    ])));

    // Act
    let first = template.row("a", &json!({"title": "one", "size": 1}));
    let second = template.row("b", &json!({"title": "two"}));

    // Assert
    for ((left, _), (right, _)) in first.entries().iter().zip(second.entries()) {
        assert!(std::ptr::eq(left.as_str(), right.as_str()));
    }
    assert_eq!(second.get("size"), Some(&Value::Null));
}

#[test]
fn should_charge_a_row_only_for_its_values_in_their_slots() {
    // Arrange
    let template = RowTemplate::whole(Some(&schema(&[
        ("title", DataType::Text),
        ("size", DataType::BigInt),
    ])));
    let payload = json!({"title": "one", "size": 1});

    // Act
    let admitted = template.row_bytes("a", &payload).expect("row bytes");

    // Assert
    assert_eq!(admitted, owned_bytes(&template.row("a", &payload)));
}

#[test]
fn should_charge_a_stored_array_for_its_elements() {
    // Arrange
    let template = RowTemplate::whole(Some(&schema(&[
        ("tags", DataType::Array(Box::new(DataType::Text))),
        ("sizes", DataType::Array(Box::new(DataType::BigInt))),
    ])));
    let stored = |values: Vec<Value>| {
        crate::types::SqlArray::from_constructor_values(values, false)
            .expect("one dimension")
            .to_storage_json()
    };
    let payload = json!({
        "tags": stored(vec![Value::String("x".repeat(100)), Value::Null, Value::String("y".into())]),
        "sizes": stored((0..5).map(Value::Int64).collect()),
    });

    // Act
    let admitted = template.row_bytes("a", &payload).expect("row bytes");

    // Assert
    let owned = owned_bytes(&template.row("a", &payload));
    assert!(
        (owned..owned + owned / 2).contains(&admitted),
        "{admitted} for {owned}"
    );
}

#[test]
fn should_keep_undeclared_keys_after_the_declared_fields() {
    // Arrange
    let template = RowTemplate::whole(Some(&schema(&[("title", DataType::Text)])));
    let payload = json!({"extra": 7, "id": "hidden", "title": "one"});

    // Act
    let row = template.row("a", &payload);

    // Assert
    let names = row.entries().iter().map(|(name, _)| name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["_id", "title", "extra"]);
    assert_eq!(row.get("extra"), Some(&Value::Int64(7)));
    assert!(template.row_bytes("a", &payload).expect("row bytes") >= owned_bytes(&row));
}

#[test]
fn should_type_undeclared_keys_as_null_in_a_typed_row() {
    // Arrange
    let template = RowTemplate::whole(Some(&schema(&[("tags", DataType::Jsonb)])));
    let payload = json!({"extra": 7, "tags": {"a": 1}});

    // Act
    let row = template.row("a", &payload);

    // Assert
    assert_eq!(
        row.data_types(),
        [DataType::Null, DataType::Jsonb, DataType::Null]
    );
    assert!(template.row_bytes("a", &payload).expect("row bytes") >= owned_bytes(&row));
}

#[test]
fn should_read_a_qualified_reference_from_its_stored_field() {
    // Arrange
    let fields = ["t.title".to_owned(), "id".to_owned(), "missing".to_owned()];
    let template = RowTemplate::projected(&fields, Some(&schema(&[("title", DataType::Text)])));

    // Act
    let row = template.row("a", &json!({"title": "one"}));

    // Assert
    let names = row.entries().iter().map(|(name, _)| name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["_id", "t.title", "missing"]);
    assert_eq!(row.entries()[1].1, Value::String("one".to_owned()));
    assert_eq!(row.entries()[2].1, Value::Null);
}

#[test]
fn should_build_one_lookup_for_all_rows_of_a_wide_table() {
    // Arrange
    let names = (0..40).map(|index| format!("c{index}")).collect::<Vec<_>>();
    let fields = names
        .iter()
        .map(|name| (name.as_str(), DataType::BigInt))
        .collect::<Vec<_>>();
    let template = RowTemplate::whole(Some(&schema(&fields)));
    let first = template.row("a", &json!({"c39": 1}));
    let second = template.row("b", &json!({"c39": 2}));

    // Act
    let value = first.get("c39").cloned();

    // Assert
    assert_eq!(value, Some(Value::Int64(1)));
    assert!(second.lookup_initialized());
    assert_eq!(second.get("c39"), Some(&Value::Int64(2)));
    assert_eq!(second.pending_lookup_bytes().expect("lookup bytes"), 0);
}

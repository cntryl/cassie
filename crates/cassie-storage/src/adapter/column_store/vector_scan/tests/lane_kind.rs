use super::*;

#[test]
fn should_bind_requested_columns_to_lanes_in_schema_order() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let fixture = fixture();
    fixture.table(
        "bound",
        vec![field("a", DataType::Int), field("b", DataType::Text)],
        Vec::new(),
    );

    // Act
    let reader = fixture
        .midge()
        .open_column_vector_reader(
            "bound",
            &[Some("b"), None, Some("a"), Some("b")],
            RowTraversal::CompleteSource,
        )
        .expect("open")
        .expect("reader");

    // Assert
    assert_eq!(
        reader.outputs(),
        &[
            ColumnVectorOutput::Lane(1),
            ColumnVectorOutput::Identity,
            ColumnVectorOutput::Lane(0),
            ColumnVectorOutput::Lane(1),
        ]
    );
}

#[test]
fn should_decline_a_name_that_is_not_a_stored_field() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let fixture = fixture();
    fixture.table("plain", vec![field("a", DataType::Int)], Vec::new());

    // Act
    let reader = fixture
        .midge()
        .open_column_vector_reader("plain", &[Some("missing")], RowTraversal::CompleteSource)
        .expect("open");

    // Assert
    assert!(reader.is_none());
}

#[test]
fn should_not_open_a_vector_reader_over_a_row_table() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let fixture = fixture();
    let schema = Schema {
        fields: vec![field("a", DataType::Int)],
    };
    let metadata = super::super::super::super::CollectionMeta::new("heap", None);
    fixture
        .midge
        .create_collection_with_meta("heap", &schema, &metadata)
        .expect("create row collection");

    // Act
    let reader = fixture
        .midge()
        .open_column_vector_reader("heap", &[Some("a")], RowTraversal::CompleteSource)
        .expect("open");

    // Assert
    assert!(reader.is_none());
}

#[test]
fn should_reject_a_value_whose_stored_tag_contradicts_its_type() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let fixture = fixture();
    fixture.table(
        "tagged",
        vec![field("a", DataType::Int)],
        vec![("1".to_owned(), serde_json::json!({"a": 1}))],
    );
    let schema = fixture.midge().row_schema("tagged").expect("row schema");
    let prefix = Midge::column_store_field_prefix(schema.relation_id, schema.fields[0].field_id);
    let stored = fixture
        .midge()
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("field entries");
    fixture
        .midge()
        .raw_put(StorageFamily::Data, &stored[0].0, b"\x05text")
        .expect("wrong-tag value");
    let controls = Fixture::controls();

    // Act
    let result = fixture.read("tagged", &["a"], RowTraversal::CompleteSource, &controls);

    // Assert
    assert!(matches!(
        result.expect_err("wrong tag"),
        StorageError::Diagnostic {
            sql_state: "XX001",
            ..
        }
    ));
}

#[test]
fn should_describe_declared_types_with_the_lane_kind_the_batch_carries() {
    // Arrange
    let types = [
        DataType::SmallInt,
        DataType::Float,
        DataType::Boolean,
        DataType::Text,
        DataType::Date,
    ];

    // Act
    let kinds = types.map(|data_type| super::super::decode::LaneKind::of(&data_type));

    // Assert
    assert_eq!(
        kinds,
        [
            super::super::decode::LaneKind::Integer,
            super::super::decode::LaneKind::Float,
            super::super::decode::LaneKind::Boolean,
            super::super::decode::LaneKind::Utf8,
            super::super::decode::LaneKind::Values,
        ]
    );
}

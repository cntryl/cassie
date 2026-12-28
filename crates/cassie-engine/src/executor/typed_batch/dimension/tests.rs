use super::{take_materialized, TypedBatch};
use crate::config::CassieRuntimeLimits;
use crate::types::{typed::TypedValue, ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

fn controls(bytes: usize) -> QueryExecutionControls {
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: bytes,
        ..CassieRuntimeLimits::default()
    };
    QueryExecutionControls::from_limits(&limits, Instant::now())
}

fn schema() -> [(ColumnName, DataType); 3] {
    [
        ("id".into(), DataType::BigInt),
        ("posted".into(), DataType::Date),
        ("activity".into(), DataType::Text),
    ]
}

fn date(day: i32) -> Value {
    Value::Typed(TypedValue::Date(day))
}

fn page(controls: &QueryExecutionControls, selection: &[usize]) -> TypedBatch {
    TypedBatch::from_columns(
        controls,
        &schema(),
        &[
            vec![Value::Int64(7), Value::Null, Value::Int64(-1)],
            vec![date(12), date(8), Value::Null],
            vec![
                Value::String("é".into()),
                Value::Null,
                Value::String(String::new()),
            ],
        ],
        3,
        Some(selection),
    )
    .expect("selected page")
}

/// Refs #1875
#[test]
fn should_assemble_selected_dimension_lanes_without_materializing_rows() {
    // Arrange
    let controls = controls(1 << 20);
    let parts = [page(&controls, &[2, 0, 2]), page(&controls, &[1, 0])];
    let before = controls.current_query_memory_bytes();
    take_materialized();

    // Act
    let merged = TypedBatch::concat_dimension(&controls, &schema(), &parts).expect("dimension");
    let values = (0..merged.len())
        .map(|lane| {
            std::array::from_fn::<_, 3, _>(|column| merged.value(column, lane).expect("cell"))
        })
        .collect::<Vec<_>>();
    drop(merged);

    // Assert
    let repeated = [Value::Int64(-1), Value::Null, Value::String(String::new())];
    let valid = [Value::Int64(7), date(12), Value::String("é".into())];
    assert_eq!(
        values,
        [
            repeated.clone(),
            valid.clone(),
            repeated,
            [Value::Null, date(8), Value::Null],
            valid,
        ]
    );
    assert_eq!(controls.current_query_memory_bytes(), before);
    assert_eq!(take_materialized(), 0);
}

/// Refs #1875
#[test]
fn should_preserve_compact_dictionary_entries_across_dimension_pages() {
    // Arrange
    let controls = controls(1 << 20);
    let parts = [
        page(&controls, &[2, 0, 1, 1, 2, 0, 1, 0]),
        page(&controls, &[0, 2, 1, 1, 0, 2, 1, 0]),
    ];

    // Act
    let merged = TypedBatch::concat_dimension(&controls, &schema(), &parts).expect("dimension");

    // Assert
    for column in 0..3 {
        assert_eq!(
            merged.lanes(column).and_then(|lanes| lanes.entry_count()),
            Some(3)
        );
    }
    assert_eq!(merged.value(2, 2).expect("NULL payload"), Value::Null);
    assert_eq!(
        merged.value(2, 8).expect("UTF-8 payload"),
        Value::String("é".into())
    );
}

/// Refs #1875
#[test]
fn should_preserve_integer_sequences_given_extreme_selected_keys() {
    // Arrange
    let controls = controls(1 << 20);
    let schema = [("id".into(), DataType::BigInt)];
    let part = |values: Vec<Value>| {
        let domain = values.len();
        TypedBatch::from_columns(&controls, &schema, &[values], domain, None).expect("keys")
    };
    let descending = [
        part(vec![Value::Int64(5), Value::Int64(2)]),
        part(vec![Value::Int64(-1)]),
    ];
    let extreme = [
        part(vec![Value::Int64(i64::MIN)]),
        part(vec![Value::Int64(i64::MAX)]),
    ];

    // Act
    let sequence = TypedBatch::concat_dimension(&controls, &schema, &descending).expect("sequence");
    let wide = TypedBatch::concat_dimension(&controls, &schema, &extreme).expect("extreme keys");

    // Assert
    assert!(sequence.lanes(0).is_none());
    assert_eq!(sequence.value(0, 2).expect("last key"), Value::Int64(-1));
    assert_eq!(wide.value(0, 0).expect("first key"), Value::Int64(i64::MIN));
    assert_eq!(wide.value(0, 1).expect("last key"), Value::Int64(i64::MAX));
}

/// Refs #1875
#[test]
fn should_keep_the_original_dimension_builder_for_unsupported_carriers() {
    // Arrange
    let controls = controls(1 << 20);
    let schema = [("flag".into(), DataType::Boolean)];
    let part = TypedBatch::from_columns(
        &controls,
        &schema,
        &[vec![Value::Bool(true), Value::Null]],
        2,
        None,
    )
    .expect("Boolean page");
    take_materialized();

    // Act
    let merged =
        TypedBatch::concat_dimension(&controls, &schema, &[part.clone(), part]).expect("dimension");

    // Assert
    assert_eq!(merged.value(0, 2).expect("flag"), Value::Bool(true));
    assert_eq!(merged.value(0, 3).expect("nullable flag"), Value::Null);
    assert_eq!(take_materialized(), 4);
}

/// Refs #1875
#[test]
fn should_release_dimension_scratch_after_memory_refusal() {
    // Arrange
    let source = controls(1 << 20);
    let parts = [page(&source, &[2, 0]), page(&source, &[1, 0])];
    let reference = controls(1 << 20);
    let complete = TypedBatch::concat_dimension(&reference, &schema(), &parts).expect("dimension");
    let peak = reference.peak_query_memory_bytes();
    drop(complete);
    let limited = controls(peak - 1);

    // Act
    let refused = TypedBatch::concat_dimension(&limited, &schema(), &parts);

    // Assert
    assert!(refused.is_err());
    assert_eq!(limited.current_query_memory_bytes(), 0);
    assert_eq!(reference.current_query_memory_bytes(), 0);
}

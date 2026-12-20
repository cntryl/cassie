use cassie::types::{DataType, Value};
use cassie_runtime::QueryResult;

const EXPECTED_IDS: [i64; 8] = [11, 29, 53, 97, 193, 389, 769, 1_009];

pub(super) fn should_return_the_positional_aliases_in_projection_order(
    query: impl FnOnce() -> QueryResult,
) {
    // Arrange
    let mut columns = vec!["row_key".to_owned()];
    columns.extend((1..=16).rev().map(|slot| format!("reading_{slot:02}")));
    let expected = EXPECTED_IDS.map(|id| {
        let mut values = vec![Value::Int64(id)];
        values.extend((1..=16).rev().map(|slot| {
            if id < 100 && slot == 1 {
                Value::Null
            } else {
                Value::Int64(100 * id + slot)
            }
        }));
        values
    });

    // Act
    let result = query();

    // Assert
    assert_eq!(result.columns().len(), columns.len());
    for (column, label) in result.columns().iter().zip(columns) {
        assert_eq!(column.name, label);
        assert_eq!(column.type_oid, DataType::BigInt.type_oid());
    }
    let mut rows = result.rows().to_vec();
    rows.sort_by_key(|row| match row.first() {
        Some(Value::Int64(key)) => *key,
        _ => panic!("expected an integer row key, got {row:?}"),
    });
    assert_eq!(rows, expected);
}

pub(super) fn should_bind_correlated_cte_aliases_and_conditional_outputs(
    query: impl FnOnce() -> QueryResult,
) {
    // Arrange
    let columns = [
        ("selected_id", DataType::BigInt),
        ("qualified", DataType::Boolean),
        ("effective", DataType::BigInt),
    ];
    let expected = [
        (11, false, 1_116),
        (29, false, 2_916),
        (53, false, 5_316),
        (97, false, 9_716),
        (193, true, 19_301),
        (389, true, 38_901),
        (769, true, 76_901),
        (1_009, true, 100_901),
    ]
    .map(|(id, qualified, effective)| {
        vec![
            Value::Int64(id),
            Value::Bool(qualified),
            Value::Int64(effective),
        ]
    });

    // Act
    let result = query();

    // Assert
    assert_eq!(result.columns().len(), columns.len());
    for (column, (label, data_type)) in result.columns().iter().zip(columns) {
        assert_eq!(column.name, label);
        assert_eq!(column.type_oid, data_type.type_oid());
    }
    assert_eq!(result.rows(), &expected);
}

pub(super) fn should_select_the_named_scalar_index(
    index: &str,
    explain: impl FnOnce() -> QueryResult,
) {
    // Arrange
    let expected_plan_fragments = ["access_path=index_seek", "fallback_reason=none", index];

    // Act
    let result = explain();

    // Assert
    let [row] = result.rows() else {
        panic!("expected one EXPLAIN row");
    };
    let [Value::String(plan)] = row.as_slice() else {
        panic!("expected textual EXPLAIN, got {row:?}");
    };
    for fragment in expected_plan_fragments {
        assert!(plan.contains(fragment), "{plan}");
    }
}

use super::{source_values, BatchRow, Value};

#[test]
fn should_refuse_a_source_row_of_another_width_than_its_columns() {
    // Arrange
    let row = || {
        BatchRow::new(vec![
            ("a.x".into(), Value::Int64(1)),
            ("a.y".into(), Value::Int64(2)),
        ])
    };

    // Act
    let found =
        [1, 2, 3].map(|width| source_values(row(), width).map_err(|error| error.to_string()));

    // Assert
    assert_eq!(
        found,
        [
            Err("the source of the write returned 2 columns, but 1 were bound".to_owned()),
            Ok(vec![Value::Int64(1), Value::Int64(2)]),
            Err("the source of the write returned 2 columns, but 3 were bound".to_owned()),
        ]
    );
}

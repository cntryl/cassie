//! Nested views read their underlying column through one level.
use super::*;

fn controls() -> QueryExecutionControls {
    let limits = crate::config::CassieRuntimeLimits::default();
    QueryExecutionControls::from_limits(&limits, std::time::Instant::now())
}

fn cells(column: &Column) -> Vec<Option<i64>> {
    (0..column.len())
        .map(|lane| match column.cell(lane).expect("cell") {
            Cell::Integer(value) => Some(value),
            Cell::Null => None,
            _ => panic!("integer cell"),
        })
        .collect()
}

fn depth(column: &Column) -> usize {
    match &column.0.get().storage {
        Storage::Gather { parent, .. } | Storage::Slice { parent, .. } => 1 + depth(parent),
        _ => 0,
    }
}

#[test]
fn should_read_nested_gathers_through_one_view_of_the_base_column() {
    // Arrange
    let controls = controls();
    let base = Column::from_values(
        &controls,
        &DataType::BigInt,
        &[
            Value::Int64(10),
            Value::Null,
            Value::Int64(30),
            Value::Int64(40),
            Value::Int64(50),
        ],
    )
    .expect("base");
    let sliced = base.slice(&controls, 1, 4).expect("slice");
    let gathered = sliced.gather(&controls, &[3, 0, 2, 0]).expect("gather");

    // Act
    let nested = gathered.gather(&controls, &[1, 3, 2, 0]).expect("nested");

    // Assert
    assert_eq!(cells(&gathered), [Some(50), None, Some(40), None]);
    assert_eq!(cells(&nested), [None, None, Some(40), Some(50)]);
    assert_eq!((depth(&gathered), depth(&nested)), (1, 1));
}

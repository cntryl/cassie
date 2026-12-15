//! Dictionary encoding keeps first-seen codes for runs and recurring values.
use super::*;

fn controls() -> QueryExecutionControls {
    let limits = crate::config::CassieRuntimeLimits::default();
    QueryExecutionControls::from_limits(&limits, std::time::Instant::now())
}

fn text(column: &Column) -> Vec<Option<String>> {
    (0..column.len())
        .map(|lane| match column.cell(lane).expect("cell") {
            Cell::Text(value) => Some(value.to_owned()),
            Cell::Scalar(Value::String(value)) => Some(value.clone()),
            Cell::Null => None,
            other => panic!("text cell, got {other:?}"),
        })
        .collect()
}

fn dictionary_codes(column: &Column) -> Option<Vec<usize>> {
    match &column.0.get().storage {
        Storage::Dictionary { codes, .. } => Some(codes.get().clone()),
        _ => None,
    }
}

#[test]
fn should_reuse_first_seen_codes_for_runs_with_recurring_values() {
    // Arrange
    let controls = controls();
    let spelled = [
        "b", "b", "b", "a", "a", "b", "c", "c", "c", "a", "a", "a", "b", "b", "c", "c", "c", "a",
    ];
    let mut values: Vec<Value> = spelled
        .iter()
        .map(|value| Value::String((*value).into()))
        .collect();
    values[4] = Value::Null;

    // Act
    let column = Column::from_values(&controls, &DataType::Text, &values).expect("column");

    // Assert
    let codes = dictionary_codes(&column).expect("dictionary storage");
    assert_eq!(codes[..9], [0, 0, 0, 1, 2, 0, 3, 3, 3]);
    let expected: Vec<Option<String>> = values
        .iter()
        .map(|value| match value {
            Value::String(value) => Some(value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text(&column), expected);
}

#[test]
fn should_keep_plain_storage_past_sixty_four_distinct_values() {
    // Arrange
    let controls = controls();
    let values: Vec<Value> = (0..65)
        .flat_map(|day| {
            let value = Value::String(format!("2025-01-{day:03}"));
            [
                value.clone(),
                value.clone(),
                value.clone(),
                value.clone(),
                value,
            ]
        })
        .collect();

    // Act
    let column = Column::from_values(&controls, &DataType::Text, &values).expect("column");

    // Assert
    assert_eq!(dictionary_codes(&column), None);
    assert_eq!(text(&column)[320], Some("2025-01-064".to_owned()));
}

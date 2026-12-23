use super::*;
use crate::types::extended::ExtendedType;

fn typed(kind: ExtendedType, text: &str) -> Value {
    Value::Typed(kind.parse_text(text).unwrap())
}

const TIMESTAMP: ExtendedType = ExtendedType::Timestamp { precision: None };
const INSTANT: ExtendedType = ExtendedType::TimestampTz { precision: None };

#[test]
fn should_bound_text_by_the_literal_start_of_a_pattern() {
    // Arrange
    let patterns = [
        ("ab%", ("ab", false)),
        ("ab", ("ab", true)),
        ("a_b", ("a", false)),
        ("a\\%b%", ("a%b", false)),
        ("a\\\\", ("a\\", true)),
        ("a\\", ("a", false)),
        ("%", ("", false)),
        ("", ("", true)),
    ];

    // Act
    let starts = patterns.map(|(pattern, _)| literal_start(pattern, Some('\\')));

    // Assert
    for (start, (pattern, (text, whole))) in starts.into_iter().zip(patterns) {
        assert_eq!(start, (text.to_owned(), whole), "{pattern}");
    }
}

#[test]
fn should_end_a_prefix_after_its_last_character_that_has_a_next_one() {
    // Arrange
    let last = char::MAX;
    let starts = [
        "ab".to_owned(),
        format!("a{last}"),
        last.to_string(),
        "\u{d7ff}".to_owned(),
    ];

    // Act
    let ends = starts.map(|start| text_after(&start));

    // Assert
    assert_eq!(
        ends,
        [
            Some("ac".to_owned()),
            Some("b".to_owned()),
            None,
            Some("\u{e000}".to_owned())
        ]
    );
}

#[test]
fn should_compare_a_date_with_the_day_of_a_timestamp() {
    // Arrange
    let day = |text| typed(ExtendedType::Date, text);
    let noon = typed(TIMESTAMP, "2024-01-01 12:00");
    let midnight = typed(TIMESTAMP, "2024-01-01");

    // Act
    let bounds = |op: BinaryOp, at: &Value| bounds_on(&DataType::Date, op, at.clone()).unwrap();

    // Assert
    assert_eq!(bounds(BinaryOp::Eq, &noon), [(BinaryOp::Eq, Value::Null)]);
    assert_eq!(
        bounds(BinaryOp::Gte, &noon),
        [(BinaryOp::Gt, day("2024-01-01"))]
    );
    assert_eq!(
        bounds(BinaryOp::Lt, &noon),
        [(BinaryOp::Lte, day("2024-01-01"))]
    );
    assert_eq!(
        bounds(BinaryOp::Eq, &midnight),
        [(BinaryOp::Eq, day("2024-01-01"))]
    );
    assert_eq!(
        bounds(BinaryOp::Lt, &midnight),
        [(BinaryOp::Lt, day("2024-01-01"))]
    );
}

#[test]
fn should_widen_a_comparison_that_depends_on_the_time_zone() {
    // Arrange
    let at = typed(INSTANT, "2024-01-02 00:00+00");

    // Act
    let equal = bounds_on(&DataType::Timestamp, BinaryOp::Eq, at.clone());
    let later = bounds_on(&DataType::Timestamp, BinaryOp::Gt, at);
    let forever = bounds_on(
        &DataType::Timestamp,
        BinaryOp::Lt,
        typed(INSTANT, "infinity"),
    );

    // Assert
    assert_eq!(
        equal,
        Some(vec![
            (BinaryOp::Gte, typed(TIMESTAMP, "2023-12-31 22:00")),
            (BinaryOp::Lte, typed(TIMESTAMP, "2024-01-03 02:00")),
        ])
    );
    assert_eq!(
        later,
        Some(vec![(BinaryOp::Gte, typed(TIMESTAMP, "2023-12-31 22:00"))])
    );
    assert_eq!(
        forever,
        Some(vec![(BinaryOp::Lte, typed(TIMESTAMP, "infinity"))])
    );
}

#[test]
fn should_decline_constants_that_an_index_key_cannot_hold() {
    // Arrange
    let numeric = DataType::Extended(ExtendedType::Numeric(None));

    // Act
    let double_for_numeric = bounds_on(&numeric, BinaryOp::Eq, Value::Float64(7.5));
    let large_double = bounds_on(&DataType::BigInt, BinaryOp::Eq, Value::Float64(1e17));
    let text_for_integer = bounds_on(&DataType::Int, BinaryOp::Eq, Value::String("7".to_owned()));
    let null = bounds_on(&DataType::Int, BinaryOp::Gt, Value::Null);

    // Assert
    assert_eq!(double_for_numeric, None);
    assert_eq!(large_double, None);
    assert_eq!(text_for_integer, None);
    assert_eq!(null, Some(vec![(BinaryOp::Eq, Value::Null)]));
}

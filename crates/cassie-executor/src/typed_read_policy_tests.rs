use super::{
    direct_proven_value, row_lane_conversion, ProvenLayout, ProvenValue, RowLaneConversion,
};
use cassie_core::types::{DataType, Value};

#[test]
fn should_resolve_shuffled_plain_proven_fields_to_catalog_order() {
    // Arrange
    let stored = ["count".to_owned(), "label".to_owned()];
    let count = DataType::BigInt;
    let label = DataType::Text;
    let schema = [("label", &label), ("count", &count)];

    // Act
    let layout = ProvenLayout::resolve(&stored, schema.into_iter()).expect("plain layout");

    // Assert
    assert_eq!(layout.lane(0), 1);
    assert_eq!(layout.lane(1), 0);
}

#[test]
fn should_decline_proven_fields_that_need_typed_fallback() {
    // Arrange
    let stored = ["payload".to_owned()];
    let json = DataType::Jsonb;

    // Act
    let layout = ProvenLayout::resolve(&stored, [("payload", &json)].into_iter());
    let different_case = ProvenLayout::resolve(&stored, [("Payload", &DataType::Text)].into_iter());

    // Assert
    assert!(layout.is_none());
    assert!(different_case.is_none());
}

#[test]
fn should_reject_the_reserved_identity_from_a_proven_layout() {
    // Arrange
    let stored = ["_id".to_owned()];
    let text = DataType::Text;

    // Act
    let layout = ProvenLayout::resolve(&stored, [("_id", &text)].into_iter());

    // Assert
    assert!(layout.is_none());
}

#[test]
fn should_select_the_typed_conversion_for_row_lane_fields() {
    // Arrange
    let integer = DataType::BigInt;
    let date = DataType::Date;
    let float = DataType::Float;

    // Act
    let integer_conversion = row_lane_conversion("count", &integer);
    let date_conversion = row_lane_conversion("created", &date);
    let identity_conversion = row_lane_conversion("_id", &DataType::Text);
    let float_conversion = row_lane_conversion("score", &float);

    // Assert
    assert_eq!(integer_conversion, Some(RowLaneConversion::Native));
    assert_eq!(date_conversion, Some(RowLaneConversion::Text));
    assert_eq!(identity_conversion, None);
    assert_eq!(float_conversion, Some(RowLaneConversion::Native));
}

#[test]
fn should_convert_only_proven_values_that_match_their_typed_carrier() {
    // Arrange
    let integer = DataType::BigInt;
    let text = DataType::Text;
    let date = DataType::Date;

    // Act
    let converted_integer = direct_proven_value(ProvenValue::Integer(41), &integer);
    let converted_text = direct_proven_value(ProvenValue::Text("label".to_owned()), &text);
    let date_fallback = direct_proven_value(ProvenValue::Text("2026-12-18".to_owned()), &date);
    let wrong_carrier = direct_proven_value(ProvenValue::Integer(41), &text);
    let boolean = direct_proven_value(ProvenValue::Boolean(true), &DataType::Boolean);
    let null = direct_proven_value(ProvenValue::Null, &DataType::Jsonb);

    // Assert
    assert_eq!(converted_integer, Ok(Value::Int64(41)));
    assert_eq!(converted_text, Ok(Value::String("label".to_owned())));
    assert_eq!(
        date_fallback,
        Err(ProvenValue::Text("2026-12-18".to_owned()))
    );
    assert_eq!(wrong_carrier, Err(ProvenValue::Integer(41)));
    assert_eq!(boolean, Ok(Value::Bool(true)));
    assert_eq!(null, Ok(Value::Null));
}

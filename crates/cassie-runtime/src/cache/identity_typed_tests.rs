//! Parameters that compare as equal but are written differently stay apart.

use cassie_core::types::{DataType, ExtendedType, RecordValue, SqlArray, TypedValue, Value};

use super::hash_params;

const INTERVAL: ExtendedType = ExtendedType::Interval { typmod: -1 };
const NUMERIC: ExtendedType = ExtendedType::Numeric(None);

fn typed(kind: ExtendedType, text: &str) -> Value {
    Value::Typed(kind.parse_text(text).expect("typed input"))
}

fn array(element: Value) -> Value {
    Value::Array(SqlArray::from_elements(vec![element]).expect("array"))
}

fn record(field: Value, kind: ExtendedType) -> Value {
    Value::Typed(TypedValue::Record(RecordValue::anonymous(vec![(
        field,
        DataType::Extended(kind),
    )])))
}

fn equal_values_written_differently() -> Vec<(ExtendedType, Value, Value)> {
    [
        (INTERVAL, "1 month", "30 days"),
        (INTERVAL, "1 day", "24 hours"),
        (NUMERIC, "1.0", "1.00"),
    ]
    .into_iter()
    .map(|(kind, left, right)| (kind, typed(kind, left), typed(kind, right)))
    .collect()
}

#[test]
fn should_separate_equal_scalar_parameters_written_differently() {
    // Arrange
    let pairs = equal_values_written_differently();

    for (_, left, right) in pairs {
        // Act
        let identities = [
            hash_params(std::slice::from_ref(&left)),
            hash_params(std::slice::from_ref(&right)),
        ];

        // Assert
        assert_ne!(identities[0], identities[1], "{left:?} and {right:?}");
    }
}

#[test]
fn should_separate_inet_from_cidr_parameters() {
    // Arrange
    let inet = typed(ExtendedType::Inet, "10.0.0.0/8");
    let cidr = typed(ExtendedType::Cidr, "10.0.0.0/8");

    // Act
    let identities = [
        hash_params(std::slice::from_ref(&inet)),
        hash_params(std::slice::from_ref(&cidr)),
        hash_params(&[array(inet)]),
        hash_params(&[array(cidr)]),
    ];

    // Assert
    assert_ne!(identities[0], identities[1]);
    assert_ne!(identities[2], identities[3]);
}

#[test]
fn should_separate_equal_parameters_inside_containers() {
    // Arrange
    let pairs = equal_values_written_differently();

    for (kind, left, right) in pairs {
        // Act
        let arrays = [
            hash_params(&[array(left.clone())]),
            hash_params(&[array(right.clone())]),
        ];
        let records = [
            hash_params(&[record(left.clone(), kind)]),
            hash_params(&[record(right.clone(), kind)]),
        ];

        // Assert
        assert_ne!(arrays[0], arrays[1], "array of {left:?} and {right:?}");
        assert_ne!(records[0], records[1], "record of {left:?} and {right:?}");
    }
}

#[test]
fn should_separate_equal_json_numbers_written_differently() {
    // Arrange
    let left: serde_json::Value = serde_json::from_str(r#"{"n":1.0}"#).expect("json");
    let right: serde_json::Value = serde_json::from_str(r#"{"n":1.00}"#).expect("json");

    // Act
    let identities = [
        hash_params(&[Value::Json(left)]),
        hash_params(&[Value::Json(right)]),
    ];

    // Assert
    assert_ne!(identities[0], identities[1]);
}

#[test]
fn should_give_identical_parameters_one_identity() {
    // Arrange
    let parameters = || {
        vec![
            typed(INTERVAL, "1 month 2 days"),
            typed(NUMERIC, "-1.50"),
            typed(ExtendedType::Cidr, "10.0.0.0/8"),
            array(typed(NUMERIC, "1.00")),
            record(typed(INTERVAL, "24 hours"), INTERVAL),
        ]
    };

    // Act
    let identities = [hash_params(&parameters()), hash_params(&parameters())];

    // Assert
    assert_eq!(identities[0], identities[1]);
}

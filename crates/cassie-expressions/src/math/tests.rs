use std::convert::Infallible;

use cassie_core::types::extended::numeric::Numeric;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;

use super::{evaluate, Error};

fn evaluate_without_numeric_power(
    name: &str,
    args: &[Value],
) -> Option<Result<Value, Error<Infallible>>> {
    evaluate(
        name,
        args,
        |_, _| unreachable!("numeric power was not expected"),
        || Ok(()),
    )
}

#[test]
fn should_choose_numeric_power_for_exact_decimal_inputs() {
    // Arrange
    let args = [
        Value::Typed(TypedValue::Numeric(Numeric::from_i64(2))),
        Value::Typed(TypedValue::Numeric(Numeric::from_i64(3))),
    ];
    let mut admitted_inputs = None;

    // Act
    let result = evaluate(
        "power",
        &args,
        |base, exponent| {
            admitted_inputs = Some((base.clone(), exponent.clone()));
            Ok::<_, Infallible>(Numeric::from_i64(8))
        },
        || Ok(()),
    );

    // Assert
    assert_eq!(
        admitted_inputs,
        Some((Numeric::from_i64(2), Numeric::from_i64(3)))
    );
    assert!(matches!(
        result,
        Some(Ok(Value::Typed(TypedValue::Numeric(value))))
            if value.compare(&Numeric::from_i64(8)).is_eq()
    ));
}

#[test]
fn should_choose_float_power_when_float_input_selects_that_overload() {
    // Arrange
    let args = [
        Value::Typed(TypedValue::Numeric(Numeric::from_i64(2))),
        Value::Float64(3.0),
    ];
    let mut numeric_kernel_called = false;

    // Act
    let result = evaluate(
        "power",
        &args,
        |_, _| {
            numeric_kernel_called = true;
            Ok::<_, Infallible>(Numeric::from_i64(8))
        },
        || Ok(()),
    );

    // Assert
    assert!(!numeric_kernel_called);
    assert!(
        matches!(result, Some(Ok(Value::Float64(value))) if value.to_bits() == 8.0_f64.to_bits())
    );
}

#[test]
fn should_use_float_power_when_real_is_mixed_with_numeric() {
    // Arrange
    let args = [
        Value::Typed(TypedValue::Real(2.0)),
        Value::Typed(TypedValue::Numeric(Numeric::from_i64(3))),
    ];

    // Act
    let result = evaluate_without_numeric_power("power", &args);

    // Assert
    assert!(
        matches!(result, Some(Ok(Value::Float64(value))) if value.to_bits() == 8.0_f64.to_bits())
    );
}

#[test]
fn should_short_circuit_null_power_before_conversion_or_admission() {
    // Arrange
    let numeric = [
        Value::Typed(TypedValue::Numeric(Numeric::from_i64(2))),
        Value::Null,
    ];
    let floating = [Value::Null, Value::String("invalid float".to_owned())];

    // Act
    let exact = evaluate_without_numeric_power("power", &numeric);
    let approximate = evaluate_without_numeric_power("power", &floating);

    // Assert
    assert!(matches!(exact, Some(Ok(Value::Null))));
    assert!(matches!(approximate, Some(Ok(Value::Null))));
}

#[test]
fn should_preserve_exact_degree_trigonometric_results() {
    // Arrange
    let cases: [(&str, f64, f64); 4] = [
        ("sind", 30.0, 0.5),
        ("sind", 90.0, 1.0),
        ("cosd", 60.0, 0.5),
        ("tand", 45.0, 1.0),
    ];

    // Act
    let results = cases
        .map(|(name, value, _)| evaluate_without_numeric_power(name, &[Value::Float64(value)]));

    // Assert
    for ((_, _, expected), result) in cases.into_iter().zip(results) {
        assert!(
            matches!(result, Some(Ok(Value::Float64(value))) if value.to_bits() == expected.to_bits())
        );
    }
}

#[test]
fn should_report_float_power_range_errors() {
    // Arrange
    let overflow = [Value::Float64(1e308), Value::Float64(2.0)];
    let underflow = [Value::Float64(1e-300), Value::Float64(2.0)];

    // Act
    let overflow_result = evaluate_without_numeric_power("power", &overflow);
    let underflow_result = evaluate_without_numeric_power("power", &underflow);

    // Assert
    assert!(matches!(
        overflow_result,
        Some(Err(Error::FloatPowerOverflow))
    ));
    assert!(matches!(
        underflow_result,
        Some(Err(Error::FloatPowerUnderflow))
    ));
}

/// Refs #2959
#[test]
fn should_pass_an_interruption_through_numeric_logarithms() {
    // Arrange
    let numeric = |value| Value::Typed(TypedValue::Numeric(Numeric::from_i64(value)));
    let calls: [(&str, Vec<Value>); 4] = [
        ("ln", vec![numeric(2)]),
        ("log", vec![numeric(2)]),
        ("log10", vec![numeric(2)]),
        ("log", vec![numeric(2), numeric(3)]),
    ];

    // Act
    let results = calls.map(|(name, args)| {
        evaluate(
            name,
            &args,
            |_, _| unreachable!("numeric power was not expected"),
            || Err("canceled"),
        )
    });

    // Assert
    for result in results {
        assert!(matches!(result, Some(Err(Error::Caller("canceled")))));
    }
}

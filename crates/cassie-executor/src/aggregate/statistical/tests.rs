use super::{numeric_heap_bytes, FloatCast, Kind, Moments, ResultFamily, StatisticalAccumulator};
use cassie_core::types::extended::numeric::{math as numeric_math, Numeric};
use cassie_core::types::Value;

#[test]
fn should_count_statistical_numeric_magnitudes_at_byte_boundaries() {
    // Arrange
    let cases = [
        (Numeric::from_i64(0), 0),
        (Numeric::from_i64(1), 1),
        (Numeric::from_i64(-255), 1),
        (Numeric::from_i64(256), 2),
        (Numeric::from_i64(-256), 2),
        (Numeric::NaN, 0),
        (Numeric::Infinity, 0),
        (Numeric::NegInfinity, 0),
    ];

    // Act / Assert
    for (value, expected) in cases {
        let actual = numeric_heap_bytes(&value);
        // Assert
        assert_eq!(actual, expected);
        assert_eq!(
            actual,
            cassie_core::types::typed::TypedValue::Numeric(value).heap_bytes()
        );
    }
}

#[test]
fn should_count_exact_statistical_state_after_update_with_merge() {
    // Arrange
    let mut left = accumulator("var_pop");
    let mut right = accumulator("var_pop");
    left.update("var_pop", &Value::Int64(256))
        .expect("first input");
    right
        .update("var_pop", &Value::Int64(-256))
        .expect("second input");

    // Act
    let before = left.retained_heap_bytes();
    left.merge(&right).expect("merge states");

    // Assert
    assert_eq!(before, 5); // 256 uses two bytes; its square uses three.
    assert_eq!(left.retained_heap_bytes(), 3); // Sum is zero; squares total 131072.
}

#[test]
fn should_preserve_right_exact_statistical_state_after_merge() {
    // Arrange
    let mut left = accumulator("var_pop");
    let mut right = accumulator("var_pop");
    left.update("var_pop", &Value::Int64(1))
        .expect("left input");
    right
        .update("var_pop", &Value::Int64(3))
        .expect("right input");
    right
        .update("var_pop", &Value::Int64(5))
        .expect("right input");
    let right_before = right.clone().finish().expect("right result");

    // Act
    left.merge(&right).expect("exact partial merge");

    // Assert
    assert_eq!(
        right.finish().expect("unchanged right result"),
        right_before
    );
    let expected = numeric_math::divide(&Numeric::from_i128(8), &Numeric::from_i128(3))
        .expect("expected variance");
    assert_eq!(
        left.finish().expect("merged result"),
        Value::Typed(cassie_core::types::typed::TypedValue::Numeric(expected))
    );
}

#[test]
fn should_leave_left_moments_empty_when_exact_merge_count_overflows() {
    // Arrange
    let mut left = accumulator("var_pop");
    let mut right = accumulator("var_pop");
    left.update("var_pop", &Value::Int64(1))
        .expect("left input");
    right
        .update("var_pop", &Value::Int64(2))
        .expect("right input");
    let Moments::Exact(state) = &mut left.moments else {
        panic!("exact moments");
    };
    state.count = usize::MAX;

    // Act
    let result = left.merge(&right);

    // Assert
    assert!(result.is_err());
    assert!(matches!(left.moments, Moments::Empty));
    assert!(left.result_family == Some(ResultFamily::Numeric));
    assert!(matches!(right.moments, Moments::Exact(_)));
}

fn kind_for(name: &str) -> Kind {
    match name {
        "var_pop" => Kind {
            sample: false,
            standard_deviation: false,
        },
        "var_samp" => Kind {
            sample: true,
            standard_deviation: false,
        },
        other => panic!("unsupported test aggregate {other}"),
    }
}

fn accumulator(name: &str) -> StatisticalAccumulator {
    StatisticalAccumulator::new(kind_for(name), None)
}

fn explicit_float_accumulator(name: &str) -> StatisticalAccumulator {
    StatisticalAccumulator::new(kind_for(name), Some(FloatCast::Float8))
}

fn explicit_real_accumulator(name: &str) -> StatisticalAccumulator {
    StatisticalAccumulator::new(kind_for(name), Some(FloatCast::Real))
}

#[test]
fn should_use_postgresql_transition_for_explicit_real_inputs() {
    // Arrange
    let mut state = explicit_real_accumulator("var_pop");
    for value in [1.0_f32, 2.0, 4.0] {
        state
            .update(
                "var_pop",
                &Value::Typed(cassie_core::types::typed::TypedValue::Real(value)),
            )
            .expect("REAL input");
    }

    // Act / Assert
    // Assert
    assert_eq!(
        state.finish().expect("REAL variance"),
        Value::Float64(1.555_555_555_555_555_6)
    );
}

#[test]
fn should_use_postgresql_rounding_for_explicit_float_variance() {
    // Arrange
    let mut cast = explicit_float_accumulator("var_pop");
    let mut uncast = accumulator("var_pop");
    for value in [1.0, 2.0, 4.0] {
        cast.update("var_pop", &Value::Float64(value))
            .expect("cast input");
        uncast
            .update("var_pop", &Value::Float64(value))
            .expect("uncast input");
    }

    // Act / Assert
    // Assert
    assert_eq!(
        cast.finish().expect("cast result"),
        Value::Float64(1.555_555_555_555_555_6)
    );
    assert_eq!(
        uncast.finish().expect("legacy uncast result"),
        Value::Float64(1.555_555_555_555_555_4)
    );
}

#[test]
fn should_reject_explicit_float_variance_overflow_without_losing_error_order() {
    // Arrange
    let mut overflow = explicit_float_accumulator("var_pop");
    let mut nan_first = explicit_float_accumulator("var_pop");
    nan_first
        .update("var_pop", &Value::Float64(f64::NAN))
        .expect("NaN");

    // Act
    overflow
        .update("var_pop", &Value::Float64(1e308))
        .expect("first finite input");
    let error = overflow
        .update("var_pop", &Value::Float64(1e308))
        .expect_err("overflow");
    nan_first
        .update("var_pop", &Value::Float64(1e308))
        .expect("first after NaN");
    nan_first
        .update("var_pop", &Value::Float64(1e308))
        .expect("second after NaN");

    // Assert
    assert!(
        matches!(error, super::AggregateError::TypeInput(ref error) if error.sqlstate == "22003" && error.message == "value out of range: overflow")
    );
    assert_eq!(
        overflow
            .finish()
            .expect("failed transition keeps prior state"),
        Value::Float64(0.0)
    );
    assert!(
        matches!(nan_first.finish().expect("NaN result"), Value::Float64(value) if value.is_nan())
    );
}

#[test]
fn should_keep_explicit_float_null_with_singleton_infinity_semantics() {
    // Arrange
    let mut population = explicit_float_accumulator("var_pop");
    let mut sample = explicit_float_accumulator("var_samp");
    for state in [&mut population, &mut sample] {
        state.update("variance", &Value::Null).expect("NULL");
        state
            .update("variance", &Value::Float64(f64::INFINITY))
            .expect("infinity");
    }

    // Act / Assert
    // Assert
    assert!(
        matches!(population.finish().expect("population"), Value::Float64(value) if value.is_nan())
    );
    assert_eq!(sample.finish().expect("sample"), Value::Null);
}

#[test]
fn should_keep_explicit_float_state_order_sensitive_with_reject_wrong_carriers() {
    // Arrange
    let mut state = explicit_float_accumulator("var_pop");
    state
        .update("var_pop", &Value::Float64(1.0))
        .expect("first float");

    // Act
    let invalid = state.update("var_pop", &Value::Int64(2));

    // Assert
    assert!(invalid.is_err());
    assert!(state.requires_row_order());
    assert_eq!(
        state.finish().expect("unchanged state"),
        Value::Float64(0.0)
    );
}

#[test]
fn should_preserve_partial_merge_failure_state_for_explicit_float() {
    // Arrange
    let mut left = explicit_float_accumulator("var_pop");
    let mut right = explicit_float_accumulator("var_pop");
    left.update("var_pop", &Value::Float64(1e308))
        .expect("left");
    right
        .update("var_pop", &Value::Float64(1e308))
        .expect("right");

    // Act
    let error = left.merge(&right).expect_err("finite sum overflow");

    // Assert
    assert!(
        matches!(error, super::AggregateError::TypeInput(ref error) if error.sqlstate == "22003")
    );
    assert_eq!(
        left.finish().expect("failed merge leaves no moments"),
        Value::Null
    );
    assert_eq!(
        right.finish().expect("right stays intact"),
        Value::Float64(0.0)
    );
}

#[test]
fn should_reject_merging_different_explicit_float_carriers() {
    // Arrange
    let mut float = explicit_float_accumulator("var_pop");
    let mut real = explicit_real_accumulator("var_pop");
    float
        .update("var_pop", &Value::Float64(1.0))
        .expect("FLOAT8");
    real.update(
        "var_pop",
        &Value::Typed(cassie_core::types::typed::TypedValue::Real(2.0)),
    )
    .expect("REAL");

    // Act
    let result = float.merge(&real);

    // Assert
    assert!(result.is_err());
    assert_eq!(
        float.finish().expect("failed merge leaves no moments"),
        Value::Null
    );
    assert_eq!(
        real.finish().expect("right remains intact"),
        Value::Float64(0.0)
    );
}

#[test]
fn should_merge_exact_population_variance_partials() {
    // Arrange
    let mut left = accumulator("var_pop");
    left.update("var_pop", &Value::Int64(1))
        .expect("first partial input");
    left.update("var_pop", &Value::Int64(3))
        .expect("second partial input");
    let mut right = accumulator("var_pop");
    right
        .update("var_pop", &Value::Int64(5))
        .expect("third partial input");

    // Act
    left.merge(&right).expect("merge partial moments");
    let result = left.finish().expect("population variance result");
    let expected = numeric_math::divide(&Numeric::from_i128(8), &Numeric::from_i128(3))
        .expect("expected population variance");

    // Assert
    assert_eq!(
        result,
        Value::Typed(cassie_core::types::typed::TypedValue::Numeric(expected))
    );
}

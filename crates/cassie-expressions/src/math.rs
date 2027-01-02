//! SQL mathematical builtins over borrowed core values.
//!
//! The SQL function registry selects each builtin. Numeric `power` delegates
//! only its admitted kernel to the caller so the database runtime can own
//! query memory and interruption controls without moving into this crate.

use std::convert::Infallible;

use cassie_core::types::extended::numeric::{self, Numeric};
use cassie_core::types::extended::TypeInputError;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::{FloatInputError, Value};
use cassie_sql::functions::{self, FunctionId, MathFunction};

mod special;

#[cfg(test)]
#[path = "math/tests.rs"]
mod tests;

/// A math failure before it is translated into the engine's query diagnostic.
#[derive(Debug)]
pub enum Error<E = Infallible> {
    General(String),
    Execution(String),
    Unsupported(String),
    FloatInput(FloatInputError),
    TypeInput(TypeInputError),
    FloatPowerOverflow,
    FloatPowerUnderflow,
    /// An error of a function that the caller supplied.
    Caller(E),
}

fn input_error<E>(error: TypeInputError) -> Error<E> {
    Error::TypeInput(error)
}

fn error<E>(sqlstate: &'static str, message: &str) -> Error<E> {
    input_error(TypeInputError {
        sqlstate,
        message: message.to_string(),
    })
}

fn numeric_value(value: Numeric) -> Value {
    Value::Typed(TypedValue::Numeric(value))
}

fn is_numeric(value: &Value) -> bool {
    matches!(value, Value::Typed(TypedValue::Numeric(_)))
}

fn selects_float(value: &Value) -> bool {
    matches!(value, Value::Float64(_) | Value::Typed(TypedValue::Real(_)))
}

fn to_numeric<E>(value: &Value) -> Result<Numeric, Error<E>> {
    match value {
        Value::Typed(TypedValue::Numeric(value)) => Ok(value.clone()),
        Value::Typed(TypedValue::Real(value)) => Numeric::from_f32(*value).map_err(input_error),
        Value::Int64(value) => Ok(Numeric::from_i64(*value)),
        Value::Float64(value) => Numeric::from_f64(*value).map_err(input_error),
        Value::String(text) => numeric::parse_text(text).map_err(input_error),
        _ => Err(undefined("numeric")),
    }
}

fn to_f64<E>(value: &Value) -> Result<f64, Error<E>> {
    match value {
        Value::Float64(value) => Ok(*value),
        Value::Int64(value) => Ok(cassie_core::types::numeric::i64_to_f64(*value)),
        Value::Typed(typed) => typed.as_f64().ok_or_else(|| undefined("double precision")),
        Value::String(text) => {
            cassie_core::types::float_input::parse(text).map_err(Error::FloatInput)
        }
        _ => Err(undefined("double precision")),
    }
}

fn to_i64<E>(value: &Value) -> Result<i64, Error<E>> {
    match value {
        Value::Int64(value) => Ok(*value),
        Value::String(text) => text.trim().parse::<i64>().map_err(|_| {
            error(
                "22P02",
                &format!("invalid input syntax for type integer: \"{text}\""),
            )
        }),
        Value::Typed(TypedValue::Numeric(value)) => value
            .to_i64_rounded()
            .map_err(input_error)?
            .ok_or_else(|| error("22003", "integer out of range")),
        Value::Float64(value) if value.is_finite() => format!("{:.0}", value.round_ties_even())
            .parse::<i64>()
            .map_err(|_| error("22003", "integer out of range")),
        _ => Err(undefined("integer")),
    }
}

fn undefined<E>(kind: &str) -> Error<E> {
    Error::Execution(format!("function argument does not match {kind}"))
}

fn float_range<E>(value: f64, inputs_finite: bool) -> Result<Value, Error<E>> {
    if inputs_finite && value.is_infinite() {
        return Err(error("22003", "value out of range: overflow"));
    }
    Ok(Value::Float64(value))
}

/// Evaluates `name` when the SQL registry identifies a math builtin.
///
/// `numeric_power` is invoked only after numeric overload selection and input
/// conversion. The caller owns its memory preflight, reservation, cancellation
/// checks, and result retention. `check` runs between the steps of numeric
/// logarithms, and its error stops them.
pub fn evaluate<E>(
    name: &str,
    args: &[Value],
    mut numeric_power: impl FnMut(&Numeric, &Numeric) -> Result<Numeric, E>,
    mut check: impl FnMut() -> Result<(), E>,
) -> Option<Result<Value, Error<E>>> {
    let metadata = functions::function(name)?;
    match metadata.id {
        FunctionId::Power => Some(
            if args.iter().any(is_numeric) && !args.iter().any(selects_float) {
                numeric_power_function(args, &mut numeric_power)
            } else {
                float_power_function(args)
            },
        ),
        FunctionId::Math(function) => {
            if args.iter().any(|value| matches!(value, Value::Null))
                && !matches!(function, MathFunction::WidthBucket)
            {
                Some(Ok(Value::Null))
            } else {
                Some(dispatch(function, args, &mut check))
            }
        }
        _ => None,
    }
}

fn numeric_power_function<E>(
    args: &[Value],
    numeric_power: &mut impl FnMut(&Numeric, &Numeric) -> Result<Numeric, E>,
) -> Result<Value, Error<E>> {
    let [base, exponent] = args else {
        return Err(undefined("numeric"));
    };
    if matches!(base, Value::Null) || matches!(exponent, Value::Null) {
        return Ok(Value::Null);
    }
    let base = to_numeric(base)?;
    let exponent = to_numeric(exponent)?;
    numeric_power(&base, &exponent)
        .map(numeric_value)
        .map_err(Error::Caller)
}

fn float_power_function<E>(args: &[Value]) -> Result<Value, Error<E>> {
    let [left, right] = args else {
        return Err(Error::General("function power(...) does not exist".into()));
    };
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(Value::Null);
    }
    float_power_inner(number(left)?, number(right)?).map(Value::Float64)
}

fn number<E>(value: &Value) -> Result<f64, Error<E>> {
    match value {
        Value::Float64(value) => Ok(*value),
        Value::Int64(value) => Ok(cassie_core::types::numeric::i64_to_f64(*value)),
        Value::String(value) => {
            cassie_core::types::float_input::parse(value).map_err(Error::FloatInput)
        }
        Value::Typed(TypedValue::Numeric(value)) => numeric_as_f64_inner(value),
        Value::Typed(value) => value
            .as_f64()
            .ok_or_else(|| Error::General("function power input requires double precision".into())),
        _ => Err(Error::General(
            "function power input requires double precision".into(),
        )),
    }
}

/// Converts a `numeric` value using the checked conversion rules for `float8` power.
///
/// # Errors
/// Reports a range error if a finite value overflows or a nonzero value underflows to zero.
pub fn numeric_as_f64(value: &Numeric) -> Result<f64, Error> {
    numeric_as_f64_inner(value)
}

fn numeric_as_f64_inner<E>(value: &Numeric) -> Result<f64, Error<E>> {
    let converted = value.to_f64();
    if let Numeric::Finite { mantissa, .. } = value {
        if !converted.is_finite()
            || (converted == 0.0 && mantissa.sign() != num_bigint::Sign::NoSign)
        {
            return Err(Error::FloatInput(FloatInputError::Range));
        }
    }
    Ok(converted)
}

/// Evaluates `float8` power using the selected PostgreSQL diagnostics.
///
/// # Errors
/// Reports an undefined real-valued power, overflow or underflow.
pub fn float_power(left: f64, right: f64) -> Result<f64, Error> {
    float_power_inner(left, right)
}

fn float_power_inner<E>(left: f64, right: f64) -> Result<f64, Error<E>> {
    if left == 0.0 && right < 0.0 {
        return Err(Error::General(
            "zero raised to a negative power is undefined".into(),
        ));
    }
    if left < 0.0 && right.is_finite() && right.fract() != 0.0 {
        return Err(Error::General(
            "a negative number raised to a non-integer power yields a complex result".into(),
        ));
    }
    let result = left.powf(right);
    if left.is_finite() && right.is_finite() {
        if result.is_infinite() {
            return Err(Error::FloatPowerOverflow);
        }
        if result == 0.0 && left != 0.0 {
            return Err(Error::FloatPowerUnderflow);
        }
    }
    Ok(result)
}

fn binary_numeric<E>(
    args: &[Value],
    operation: fn(&Numeric, &Numeric) -> Result<Numeric, TypeInputError>,
) -> Result<Value, Error<E>> {
    let [left, right] = args else {
        return Err(undefined("numeric"));
    };
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(Value::Null);
    }
    operation(&to_numeric(left)?, &to_numeric(right)?)
        .map(numeric_value)
        .map_err(input_error)
}

fn interruptible<E>(
    result: Result<Numeric, numeric::math::PowerError<E>>,
) -> Result<Value, Error<E>> {
    result.map(numeric_value).map_err(|error| match error {
        numeric::math::PowerError::TypeInput(error) => input_error(error),
        numeric::math::PowerError::Interruption(error) => Error::Caller(error),
    })
}

fn dispatch<E>(
    function: MathFunction,
    args: &[Value],
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<Value, Error<E>> {
    use MathFunction as F;
    let first = args.first().unwrap_or(&Value::Null);
    match function {
        F::Round | F::Trunc if args.len() == 2 => {
            let value = to_numeric(first)?;
            let scale = to_i64(&args[1])?;
            if function == F::Round {
                numeric::math::round(&value, scale)
                    .map(numeric_value)
                    .map_err(input_error)
            } else {
                Ok(numeric_value(numeric::math::trunc(&value, scale)))
            }
        }
        F::Log if args.len() == 2 => {
            if args.iter().any(selects_float) {
                return Err(Error::Execution(
                    "function log(double precision, double precision) does not exist".into(),
                ));
            }
            interruptible(numeric::math::log_with_check(
                &to_numeric(first)?,
                &to_numeric(&args[1])?,
                check,
            ))
        }
        F::Round
        | F::Trunc
        | F::Ceil
        | F::Ceiling
        | F::Floor
        | F::Sign
        | F::Sqrt
        | F::Exp
        | F::Ln
        | F::Log
        | F::Log10
            if is_numeric(first) =>
        {
            numeric_unary(function, &to_numeric(first)?, check)
        }
        F::Mod | F::Gcd | F::Lcm if args.iter().all(|value| matches!(value, Value::Int64(_))) => {
            integer_binary(function, to_i64(first)?, to_i64(&args[1])?)
        }
        F::Mod => binary_numeric(args, numeric::math::modulo),
        F::Div => binary_numeric(args, numeric::math::divide_truncated),
        F::Gcd | F::Lcm => Ok(numeric_gcd(
            function,
            &to_numeric(first)?,
            &to_numeric(&args[1])?,
        )),
        F::Scale => Ok(to_numeric(first)?
            .scale()
            .map_or(Value::Null, |scale| Value::Int64(i64::from(scale)))),
        F::MinScale => Ok(numeric::math::min_scale(&to_numeric(first)?)
            .map_or(Value::Null, |scale| Value::Int64(i64::from(scale)))),
        F::TrimScale => Ok(numeric_value(numeric::math::trim_scale(&to_numeric(
            first,
        )?))),
        F::Factorial => numeric::math::factorial(to_i64(first)?)
            .map(numeric_value)
            .map_err(input_error),
        F::WidthBucket => width_bucket(args),
        F::Random | F::RandomNormal | F::Setseed => Err(Error::Unsupported(format!(
            "{} requires a session random state",
            format!("{function:?}").to_ascii_lowercase()
        ))),
        _ => float_function(function, args),
    }
}

fn numeric_unary<E>(
    function: MathFunction,
    value: &Numeric,
    check: &mut impl FnMut() -> Result<(), E>,
) -> Result<Value, Error<E>> {
    use MathFunction as F;
    let result = match function {
        F::Round => numeric::math::round(value, 0),
        F::Trunc => Ok(numeric::math::trunc(value, 0)),
        F::Ceil | F::Ceiling => numeric::math::ceil(value),
        F::Floor => numeric::math::floor(value),
        F::Sign => Ok(numeric::math::sign(value)),
        F::Sqrt => numeric::math::sqrt(value),
        F::Exp => numeric::math::exp(value),
        F::Ln => return interruptible(numeric::math::ln_with_check(value, check)),
        _ => {
            return interruptible(numeric::math::log_with_check(
                &Numeric::from_i64(10),
                value,
                check,
            ))
        }
    };
    result.map(numeric_value).map_err(input_error)
}

fn integer_binary<E>(function: MathFunction, left: i64, right: i64) -> Result<Value, Error<E>> {
    match function {
        MathFunction::Mod => {
            if right == 0 {
                return Err(Error::General("division by zero".to_string()));
            }
            Ok(Value::Int64(left.checked_rem(right).unwrap_or(0)))
        }
        MathFunction::Gcd => {
            let gcd = num_integer::gcd(i128::from(left), i128::from(right));
            i64::try_from(gcd)
                .map(Value::Int64)
                .map_err(|_| error("22003", "bigint out of range"))
        }
        _ => {
            let lcm = num_integer::lcm(i128::from(left), i128::from(right)).abs();
            i64::try_from(lcm)
                .map(Value::Int64)
                .map_err(|_| error("22003", "bigint out of range"))
        }
    }
}

fn numeric_gcd(function: MathFunction, left: &Numeric, right: &Numeric) -> Value {
    let (
        Numeric::Finite {
            mantissa: a,
            scale: a_scale,
        },
        Numeric::Finite {
            mantissa: b,
            scale: b_scale,
        },
    ) = (left, right)
    else {
        return numeric_value(Numeric::NaN);
    };
    let scale = (*a_scale).max(*b_scale);
    let a = Numeric::rescaled_mantissa(a, *a_scale, scale);
    let b = Numeric::rescaled_mantissa(b, *b_scale, scale);
    let result = if function == MathFunction::Gcd {
        num_integer::Integer::gcd(&a, &b)
    } else {
        num_integer::Integer::lcm(&a, &b)
    };
    numeric_value(Numeric::finite(result, scale))
}

fn width_bucket<E>(args: &[Value]) -> Result<Value, Error<E>> {
    if let [operand, thresholds] = args {
        return special::width_bucket_array(operand, thresholds);
    }
    let [operand, low, high, count] = args else {
        return Err(undefined("width_bucket"));
    };
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let count = to_i64(count)?;
    let result = if [operand, low, high].into_iter().any(is_numeric) {
        numeric::math::width_bucket(
            &to_numeric(operand)?,
            &to_numeric(low)?,
            &to_numeric(high)?,
            count,
        )
        .map(Value::Int64)
        .map_err(input_error)?
    } else {
        special::width_bucket_float(to_f64(operand)?, to_f64(low)?, to_f64(high)?, count)?
    };
    match result {
        Value::Int64(value) if i32::try_from(value).is_err() => {
            Err(error("22003", "integer out of range"))
        }
        other => Ok(other),
    }
}

fn float_function<E>(function: MathFunction, args: &[Value]) -> Result<Value, Error<E>> {
    use MathFunction as F;
    if function == F::Pi {
        return Ok(Value::Float64(std::f64::consts::PI));
    }
    let x = to_f64(args.first().unwrap_or(&Value::Null))?;
    let finite = x.is_finite();
    let value = match function {
        F::Round => x.round_ties_even(),
        F::Trunc => x.trunc(),
        F::Ceil | F::Ceiling => x.ceil(),
        F::Floor => x.floor(),
        F::Sign => {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        F::Sqrt => {
            if x < 0.0 {
                return Err(error(
                    "2201F",
                    "cannot take square root of a negative number",
                ));
            }
            x.sqrt()
        }
        F::Cbrt => x.cbrt(),
        F::Exp => {
            let value = x.exp();
            if finite && value == 0.0 {
                return Err(error("22003", "value out of range: underflow"));
            }
            value
        }
        F::Ln | F::Log | F::Log10 => {
            if x == 0.0 {
                return Err(error("2201E", "cannot take logarithm of zero"));
            }
            if x < 0.0 {
                return Err(error("2201E", "cannot take logarithm of a negative number"));
            }
            if function == F::Ln {
                x.ln()
            } else {
                x.log10()
            }
        }
        F::Atan2 | F::Atan2d => {
            let y = x;
            let x = to_f64(&args[1])?;
            let radians = y.atan2(x);
            if function == F::Atan2 {
                radians
            } else {
                radians.to_degrees()
            }
        }
        _ => return special::evaluate(function, x).map(Value::Float64),
    };
    float_range(value, finite)
}

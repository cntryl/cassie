//! Variance and standard-deviation aggregate accumulators.
//!
//! The engine chooses the [`Kind`] from the function name and whether the
//! argument carries an explicit FLOAT8 or REAL cast, then folds inputs here.

mod pg_float;
#[cfg(test)]
mod tests;

use cassie_core::request::accounted::retained::{add, mul};
use cassie_core::types::extended::numeric::{math as numeric_math, Numeric};
use cassie_core::types::extended::TypeInputError;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;

pub use pg_float::FloatCast;
use pg_float::PgFloatMoments;

use super::AggregateError;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResultFamily {
    Numeric,
    Float,
}

/// Which variance or standard-deviation result an accumulator produces.
#[derive(Clone, Copy)]
pub struct Kind {
    /// Sample (`n - 1`) rather than population (`n`) normalization.
    pub sample: bool,
    /// Standard deviation rather than variance.
    pub standard_deviation: bool,
}

#[derive(Clone)]
enum Moments {
    Empty,
    Exact(ExactMoments),
    Float(FloatMoments),
    PgFloat {
        cast: FloatCast,
        state: PgFloatMoments,
    },
}

#[derive(Clone)]
struct ExactMoments {
    count: usize,
    sum: Numeric,
    sum_squares: Numeric,
}

#[derive(Clone, Copy, Default)]
struct FloatMoments {
    count: usize,
    mean: f64,
    m2: f64,
    nonfinite: bool,
}

#[derive(Clone)]
pub struct StatisticalAccumulator {
    kind: Kind,
    moments: Moments,
    result_family: Option<ResultFamily>,
}

impl StatisticalAccumulator {
    /// Creates an empty accumulator for the variance or standard-deviation
    /// `kind`. A `float_cast` marks an explicit FLOAT8 or REAL argument, which
    /// selects PostgreSQL's floating transition.
    #[must_use]
    pub fn new(kind: Kind, float_cast: Option<FloatCast>) -> Self {
        Self {
            kind,
            moments: float_cast.map_or(Moments::Empty, |cast| Moments::PgFloat {
                cast,
                state: PgFloatMoments::default(),
            }),
            result_family: None,
        }
    }

    ///
    /// # Errors
    /// Returns the accumulator error when the transition cannot be represented.
    pub fn update(&mut self, function: &str, value: &Value) -> Result<(), AggregateError> {
        if let Moments::PgFloat { cast, state } = &mut self.moments {
            let value = match (*cast, value) {
                (_, Value::Null) => return Ok(()),
                (FloatCast::Float8, Value::Float64(value)) => *value,
                (FloatCast::Real, Value::Typed(TypedValue::Real(value))) => f64::from(*value),
                _ => {
                    return Err(AggregateError::General(
                        "explicit float variance received an unexpected value carrier".into(),
                    ))
                }
            };
            state.update(value)?;
            self.result_family = Some(ResultFamily::Float);
            return Ok(());
        }
        match value {
            Value::Null => Ok(()),
            Value::Int64(value) => self.update_exact(&Numeric::from_i64(*value)),
            Value::Typed(TypedValue::Numeric(value)) => self.update_numeric(value),
            Value::Typed(TypedValue::Real(value)) => self.update_float(f64::from(*value)),
            Value::Float64(value) => self.update_float(*value),
            _ => Err(AggregateError::General(format!(
                "{function} requires a numeric input"
            ))),
        }
    }

    fn update_numeric(&mut self, value: &Numeric) -> Result<(), AggregateError> {
        if matches!(value, Numeric::Finite { .. }) {
            return self.update_exact(value);
        }
        if self.result_family.is_none() {
            self.result_family = Some(ResultFamily::Numeric);
        }
        self.promote_to_float();
        self.update_float_value(value.to_f64())
    }

    fn update_exact(&mut self, value: &Numeric) -> Result<(), AggregateError> {
        if self.result_family.is_none() {
            self.result_family = Some(ResultFamily::Numeric);
        }
        match &mut self.moments {
            Moments::Empty => {
                self.moments = Moments::Exact(ExactMoments::default());
                self.update_exact_value(value)
            }
            Moments::Exact(state) => state.update(value),
            Moments::Float(_) => self.update_float_value(value.to_f64()),
            Moments::PgFloat { .. } => {
                unreachable!("selected float input is handled before exact update")
            }
        }
    }

    fn update_float(&mut self, value: f64) -> Result<(), AggregateError> {
        self.result_family = Some(ResultFamily::Float);
        self.promote_to_float();
        self.update_float_value(value)
    }

    fn update_exact_value(&mut self, value: &Numeric) -> Result<(), AggregateError> {
        let Moments::Exact(state) = &mut self.moments else {
            unreachable!("exact statistical state was initialized")
        };
        state.update(value)
    }

    fn update_float_value(&mut self, value: f64) -> Result<(), AggregateError> {
        let Moments::Float(state) = &mut self.moments else {
            self.moments = Moments::Float(FloatMoments::default());
            let Moments::Float(state) = &mut self.moments else {
                unreachable!("floating statistical state was initialized")
            };
            return state.update(value);
        };
        state.update(value)
    }

    fn promote_to_float(&mut self) {
        let moments = std::mem::replace(&mut self.moments, Moments::Empty);
        self.moments = match moments {
            Moments::Exact(state) => Moments::Float(FloatMoments::from_exact(&state)),
            other => other,
        };
    }

    ///
    /// # Errors
    /// Returns the accumulator error when the transition cannot be represented.
    pub fn merge(&mut self, other: &Self) -> Result<(), AggregateError> {
        if self.result_family == Some(ResultFamily::Float)
            || other.result_family == Some(ResultFamily::Float)
        {
            self.result_family = Some(ResultFamily::Float);
        } else if self.result_family.is_none() {
            self.result_family = other.result_family;
        }
        let left = std::mem::replace(&mut self.moments, Moments::Empty);
        self.moments = match (left, &other.moments) {
            (
                Moments::PgFloat { cast, mut state },
                Moments::PgFloat {
                    cast: other_cast,
                    state: right,
                },
            ) if cast == *other_cast => {
                state.merge(right)?;
                Moments::PgFloat { cast, state }
            }
            (Moments::PgFloat { .. }, _) | (_, Moments::PgFloat { .. }) => {
                return Err(AggregateError::General(
                    "incompatible statistical partial states".into(),
                ));
            }
            (Moments::Exact(mut left), Moments::Exact(right)) => {
                left.merge(right)?;
                Moments::Exact(left)
            }
            (left, _) => merge_moments(left, other.moments.clone())?,
        };
        Ok(())
    }

    ///
    /// # Errors
    /// Returns the accumulator error when the transition cannot be represented.
    pub fn finish(self) -> Result<Value, AggregateError> {
        let value = match self.moments {
            Moments::Empty => return Ok(Value::Null),
            Moments::PgFloat { state, .. } => {
                return Ok(state
                    .result(self.kind.sample, self.kind.standard_deviation)
                    .map_or(Value::Null, Value::Float64))
            }
            Moments::Exact(state) => {
                let Some(result) = state.result(self.kind)? else {
                    return Ok(Value::Null);
                };
                Value::Typed(TypedValue::Numeric(result))
            }
            Moments::Float(state) => {
                let Some(result) = state.result(self.kind) else {
                    return Ok(Value::Null);
                };
                match self.result_family {
                    Some(ResultFamily::Numeric) => Value::Typed(TypedValue::Numeric(
                        Numeric::from_f64(result).map_err(numeric_error)?,
                    )),
                    Some(ResultFamily::Float) | None => Value::Float64(result),
                }
            }
        };
        Ok(value)
    }

    #[must_use]
    pub fn requires_row_order(&self) -> bool {
        matches!(self.moments, Moments::Float(_) | Moments::PgFloat { .. })
    }

    /// Conservative transition/finalization workspace, including decimal
    /// alignment, coefficient products, division formatting and sqrt temporaries.
    /// The bound counts coefficient bits as bytes before applying its multiplier.
    ///
    /// # Errors
    /// Returns the accumulator error when the transition cannot be represented.
    pub fn working_bytes(&self, input: Option<&Value>) -> Result<usize, AggregateError> {
                let mut units = 128;
        if let Moments::Exact(state) = &self.moments {
            units = add(units, numeric_work_units(&state.sum)?)?;
            units = add(units, numeric_work_units(&state.sum_squares)?)?;
        }
        match input {
            Some(Value::Typed(TypedValue::Numeric(value))) => {
                units = add(units, numeric_work_units(value)?)?;
            }
            Some(Value::Int64(_)) => units = add(units, 64)?,
            Some(_) | None if !matches!(self.moments, Moments::Exact(_)) => return Ok(0),
            _ => {}
        }
        Ok(mul(units, 64)?)
    }

    #[must_use]
    pub fn retained_heap_bytes(&self) -> usize {
        match &self.moments {
            Moments::Exact(state) => numeric_heap_bytes(&state.sum)
                .saturating_add(numeric_heap_bytes(&state.sum_squares)),
            Moments::Empty | Moments::Float(_) | Moments::PgFloat { .. } => 0,
        }
    }
}

impl Default for ExactMoments {
    fn default() -> Self {
        Self {
            count: 0,
            sum: Numeric::zero(),
            sum_squares: Numeric::zero(),
        }
    }
}

impl ExactMoments {
    fn update(&mut self, value: &Numeric) -> Result<(), AggregateError> {
        let next_count = self.count.checked_add(1).ok_or_else(count_overflow)?;
        let square = numeric_math::multiply(value, value).map_err(numeric_error)?;
        let sum = numeric_math::add(&self.sum, value).map_err(numeric_error)?;
        let sum_squares = numeric_math::add(&self.sum_squares, &square).map_err(numeric_error)?;
        self.count = next_count;
        self.sum = sum;
        self.sum_squares = sum_squares;
        Ok(())
    }

    fn merge(&mut self, other: &Self) -> Result<(), AggregateError> {
        let count = self
            .count
            .checked_add(other.count)
            .ok_or_else(count_overflow)?;
        let sum = numeric_math::add(&self.sum, &other.sum).map_err(numeric_error)?;
        let sum_squares =
            numeric_math::add(&self.sum_squares, &other.sum_squares).map_err(numeric_error)?;
        self.count = count;
        self.sum = sum;
        self.sum_squares = sum_squares;
        Ok(())
    }

    fn result(&self, kind: Kind) -> Result<Option<Numeric>, AggregateError> {
        if self.count == 0 || kind.sample && self.count < 2 {
            return Ok(None);
        }
        let n = Numeric::from_i128(i128::try_from(self.count).map_err(|_| count_overflow())?);
        let sum_squared = numeric_math::multiply(&self.sum, &self.sum).map_err(numeric_error)?;
        let scaled_squares =
            numeric_math::multiply(&self.sum_squares, &n).map_err(numeric_error)?;
        let numerator =
            numeric_math::subtract(&scaled_squares, &sum_squared).map_err(numeric_error)?;
        let denominator = if kind.sample {
            let n_minus_one =
                Numeric::from_i128(i128::try_from(self.count - 1).map_err(|_| count_overflow())?);
            numeric_math::multiply(&n, &n_minus_one).map_err(numeric_error)?
        } else {
            numeric_math::multiply(&n, &n).map_err(numeric_error)?
        };
        let variance = numeric_math::divide(&numerator, &denominator).map_err(numeric_error)?;
        if kind.standard_deviation {
            numeric_math::sqrt(&variance)
                .map(Some)
                .map_err(numeric_error)
        } else {
            Ok(Some(variance))
        }
    }
}

impl FloatMoments {
    fn update(&mut self, value: f64) -> Result<(), AggregateError> {
        let count = self.count.checked_add(1).ok_or_else(count_overflow)?;
        self.count = count;
        if !value.is_finite() {
            self.nonfinite = true;
            return Ok(());
        }
        if count == 1 {
            self.mean = value;
            return Ok(());
        }
        let delta = value - self.mean;
        self.mean += delta / cassie_core::types::numeric::usize_to_f64(count);
        self.m2 += delta * (value - self.mean);
        Ok(())
    }

    fn merge(&mut self, other: &Self) -> Result<(), AggregateError> {
        if other.count == 0 {
            return Ok(());
        }
        if self.count == 0 {
            *self = *other;
            return Ok(());
        }
        let count = self
            .count
            .checked_add(other.count)
            .ok_or_else(count_overflow)?;
        let left_count = cassie_core::types::numeric::usize_to_f64(self.count);
        let right_count = cassie_core::types::numeric::usize_to_f64(other.count);
        let total = cassie_core::types::numeric::usize_to_f64(count);
        let delta = other.mean - self.mean;
        self.mean += delta * right_count / total;
        self.m2 += other.m2 + delta * delta * left_count * right_count / total;
        self.count = count;
        self.nonfinite |= other.nonfinite;
        Ok(())
    }

    fn from_exact(state: &ExactMoments) -> Self {
        if state.count == 0 {
            return Self::default();
        }
        let count = cassie_core::types::numeric::usize_to_f64(state.count);
        let sum = state.sum.to_f64();
        let mean = sum / count;
        let m2 = state.sum_squares.to_f64() - sum * mean;
        Self {
            count: state.count,
            mean,
            m2,
            nonfinite: !mean.is_finite() || !m2.is_finite(),
        }
    }

    fn result(self, kind: Kind) -> Option<f64> {
        if self.count == 0 || kind.sample && self.count < 2 {
            return None;
        }
        let result = if self.nonfinite {
            f64::NAN
        } else {
            let denominator = if kind.sample {
                cassie_core::types::numeric::usize_to_f64(self.count - 1)
            } else {
                cassie_core::types::numeric::usize_to_f64(self.count)
            };
            self.m2 / denominator
        };
        Some(if kind.standard_deviation {
            result.sqrt()
        } else {
            result
        })
    }
}

fn merge_moments(left: Moments, right: Moments) -> Result<Moments, AggregateError> {
    match (left, right) {
        (Moments::PgFloat { .. }, _) | (_, Moments::PgFloat { .. }) => Err(AggregateError::General(
            "incompatible statistical partial states".into(),
        )),
        (Moments::Empty, right) | (right, Moments::Empty) => Ok(right),
        (Moments::Exact(mut left), Moments::Exact(right)) => {
            left.merge(&right)?;
            Ok(Moments::Exact(left))
        }
        (left, right) => {
            let mut left = as_float(left);
            left.merge(&as_float(right))?;
            Ok(Moments::Float(left))
        }
    }
}

fn as_float(moments: Moments) -> FloatMoments {
    match moments {
        Moments::Empty => FloatMoments::default(),
        Moments::Float(state) => state,
        Moments::Exact(state) => FloatMoments::from_exact(&state),
        Moments::PgFloat { .. } => unreachable!("selected float states are merged separately"),
    }
}

fn numeric_work_units(value: &Numeric) -> Result<usize, AggregateError> {
    let Numeric::Finite { mantissa, scale } = value else {
        return Ok(0);
    };
    let bits = usize::try_from(mantissa.bits()).map_err(|_| {
        AggregateError::ResourceLimit("statistical numeric coefficient bound overflow".into())
    })?;
    Ok(add(
        bits,
        usize::try_from(*scale).map_err(|_| {
            AggregateError::ResourceLimit("statistical numeric scale bound overflow".into())
        })?,
    )?)
}

fn numeric_heap_bytes(value: &Numeric) -> usize {
    match value {
        Numeric::Finite { mantissa, .. } => {
            usize::try_from(mantissa.bits().div_ceil(8)).unwrap_or(usize::MAX)
        }
        Numeric::NaN | Numeric::Infinity | Numeric::NegInfinity => 0,
    }
}

fn count_overflow() -> AggregateError {
    AggregateError::General("statistical aggregate count overflow".to_owned())
}

fn numeric_error(error: TypeInputError) -> AggregateError {
    AggregateError::TypeInput(error)
}

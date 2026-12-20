//! Paired FLOAT8 state for PostgreSQL regression aggregates.

use cassie_core::types::extended::numeric::Numeric;
use cassie_core::types::numeric::i64_to_f64;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::{FloatInputError, Value};
use num_traits::Zero;

use super::AggregateError;

/// Which two-argument statistic a regression accumulator produces.
#[derive(Clone, Copy)]
pub enum RegressionKind {
    Corr,
    CovarPop,
    CovarSamp,
    Count,
    Slope,
    Intercept,
    R2,
    Sxx,
    Sxy,
    Syy,
    AvgX,
    AvgY,
}

/// Youngs-Cramer state in PostgreSQL's `(Y, X)` argument order.
#[derive(Clone)]
pub struct RegressionAccumulator {
    kind: RegressionKind,
    count: i64,
    sum_x: f64,
    sxx: f64,
    sum_y: f64,
    syy: f64,
    sxy: f64,
}

impl RegressionAccumulator {
    /// Creates an empty accumulator for the regression `kind`.
    #[must_use]
    pub fn new(kind: RegressionKind) -> Self {
        Self {
            kind,
            count: 0,
            sum_x: 0.0,
            sxx: 0.0,
            sum_y: 0.0,
            syy: 0.0,
            sxy: 0.0,
        }
    }

    ///
    /// # Errors
    /// Returns the accumulator error when the transition cannot be represented.
    pub fn update(
        &mut self,
        function: &str,
        y_value: &Value,
        x_value: &Value,
    ) -> Result<(), AggregateError> {
        if matches!(y_value, Value::Null) || matches!(x_value, Value::Null) {
            return Ok(());
        }
        let y = float8_input(function, y_value)?;
        let x = float8_input(function, x_value)?;
        let next_count = self.count.checked_add(1).ok_or_else(count_overflow)?;
        let previous_n = i64_to_f64(self.count);
        let n = i64_to_f64(next_count);
        let sum_x = self.sum_x + x;
        let sum_y = self.sum_y + y;
        let mut sxx = self.sxx;
        let mut syy = self.syy;
        let mut sxy = self.sxy;

        if self.count > 0 {
            // Keep the operation order used by PostgreSQL's Youngs-Cramer transition.
            let tmp_x = x * n - sum_x;
            let tmp_y = y * n - sum_y;
            let scale = 1.0 / (n * previous_n);
            sxx += tmp_x * tmp_x * scale;
            syy += tmp_y * tmp_y * scale;
            sxy += tmp_x * tmp_y * scale;

            if finite_inputs_overflowed(
                [self.sum_x, self.sum_y],
                [x, y],
                [sum_x, sxx, sum_y, syy, sxy],
            ) {
                return Err(float8_range_error());
            }
            if sxx.is_infinite() {
                sxx = f64::NAN;
            }
            if syy.is_infinite() {
                syy = f64::NAN;
            }
            if sxy.is_infinite() {
                sxy = f64::NAN;
            }
        } else {
            if !x.is_finite() {
                sxx = f64::NAN;
                sxy = f64::NAN;
            }
            if !y.is_finite() {
                syy = f64::NAN;
                sxy = f64::NAN;
            }
        }

        self.count = next_count;
        self.sum_x = sum_x;
        self.sxx = sxx;
        self.sum_y = sum_y;
        self.syy = syy;
        self.sxy = sxy;
        Ok(())
    }

    ///
    /// # Errors
    /// Returns the accumulator error when the transition cannot be represented.
    pub fn merge(&mut self, other: &Self) -> Result<(), AggregateError> {
        if other.count == 0 {
            return Ok(());
        }
        if self.count == 0 {
            *self = other.clone();
            return Ok(());
        }

        let next_count = self
            .count
            .checked_add(other.count)
            .ok_or_else(count_overflow)?;
        let n1 = i64_to_f64(self.count);
        let n2 = i64_to_f64(other.count);
        let n = i64_to_f64(next_count);
        let delta_x = self.sum_x / n1 - other.sum_x / n2;
        let delta_y = self.sum_y / n1 - other.sum_y / n2;
        let sum_x = self.sum_x + other.sum_x;
        let sum_y = self.sum_y + other.sum_y;
        let sxx = self.sxx + other.sxx + n1 * n2 * delta_x * delta_x / n;
        let syy = self.syy + other.syy + n1 * n2 * delta_y * delta_y / n;
        let sxy = self.sxy + other.sxy + n1 * n2 * delta_x * delta_y / n;

        if (sum_x.is_infinite() && !self.sum_x.is_infinite() && !other.sum_x.is_infinite())
            || (sum_y.is_infinite() && !self.sum_y.is_infinite() && !other.sum_y.is_infinite())
            || (sxx.is_infinite() && !self.sxx.is_infinite() && !other.sxx.is_infinite())
            || (syy.is_infinite() && !self.syy.is_infinite() && !other.syy.is_infinite())
            || (sxy.is_infinite() && !self.sxy.is_infinite() && !other.sxy.is_infinite())
        {
            return Err(float8_range_error());
        }

        self.count = next_count;
        self.sum_x = sum_x;
        self.sxx = sxx;
        self.sum_y = sum_y;
        self.syy = syy;
        self.sxy = sxy;
        Ok(())
    }

    #[must_use]
    pub fn finish(self) -> Value {
        if matches!(self.kind, RegressionKind::Count) {
            return Value::Int64(self.count);
        }
        if self.count == 0 {
            return Value::Null;
        }
        let n = i64_to_f64(self.count);
        let result = match self.kind {
            RegressionKind::Corr if self.sxx == 0.0 || self.syy == 0.0 => None,
            RegressionKind::Corr => Some(self.sxy / (self.sxx * self.syy).sqrt()),
            RegressionKind::CovarPop => Some(self.sxy / n),
            RegressionKind::CovarSamp if self.count == 1 => None,
            RegressionKind::CovarSamp => Some(self.sxy / (n - 1.0)),
            RegressionKind::Count => unreachable!("count returns before float results"),
            RegressionKind::Slope | RegressionKind::Intercept | RegressionKind::R2
                if self.sxx == 0.0 =>
            {
                None
            }
            RegressionKind::Slope => Some(self.sxy / self.sxx),
            RegressionKind::Intercept => Some((self.sum_y - self.sum_x * self.sxy / self.sxx) / n),
            RegressionKind::R2 if self.syy == 0.0 => Some(1.0),
            RegressionKind::R2 => Some((self.sxy * self.sxy) / (self.sxx * self.syy)),
            RegressionKind::Sxx => Some(self.sxx),
            RegressionKind::Sxy => Some(self.sxy),
            RegressionKind::Syy => Some(self.syy),
            RegressionKind::AvgX => Some(self.sum_x / n),
            RegressionKind::AvgY => Some(self.sum_y / n),
        };
        result.map_or(Value::Null, Value::Float64)
    }

    #[must_use]
    pub const fn retained_heap_bytes() -> usize {
        0
    }

    /// Floating regression states stay serial so their row order is retained.
    #[must_use]
    pub const fn requires_row_order() -> bool {
        true
    }
}

fn float8_input(function: &str, value: &Value) -> Result<f64, AggregateError> {
    match value {
        Value::Int64(value) => Ok(i64_to_f64(*value)),
        Value::Float64(value) => Ok(*value),
        Value::Typed(TypedValue::Real(value)) => Ok(f64::from(*value)),
        Value::Typed(TypedValue::Numeric(value)) => {
            let converted = value.to_f64();
            if matches!(value, Numeric::Finite { mantissa, .. } if !mantissa.is_zero())
                && (converted == 0.0 || !converted.is_finite())
            {
                return Err(float8_range_error());
            }
            Ok(converted)
        }
        _ => Err(AggregateError::General(format!(
            "{function} requires FLOAT8 inputs"
        ))),
    }
}

fn finite_inputs_overflowed(previous: [f64; 2], inputs: [f64; 2], next: [f64; 5]) -> bool {
    ((next[0].is_infinite() || next[1].is_infinite())
        && !previous[0].is_infinite()
        && !inputs[0].is_infinite())
        || ((next[2].is_infinite() || next[3].is_infinite())
            && !previous[1].is_infinite()
            && !inputs[1].is_infinite())
        || (next[4].is_infinite()
            && !previous[0].is_infinite()
            && !inputs[0].is_infinite()
            && !previous[1].is_infinite()
            && !inputs[1].is_infinite())
}

fn count_overflow() -> AggregateError {
    AggregateError::General("regression aggregate count overflow".into())
}

fn float8_range_error() -> AggregateError {
    AggregateError::FloatInput(FloatInputError::Range)
}

#[cfg(test)]
mod tests {
    use super::{RegressionAccumulator, RegressionKind};
    use cassie_core::types::Value;

    fn accumulator(name: &str) -> RegressionAccumulator {
        let kind = match name {
            "regr_slope" => RegressionKind::Slope,
            "regr_count" => RegressionKind::Count,
            other => panic!("unsupported regression test aggregate {other}"),
        };
        RegressionAccumulator::new(kind)
    }

    fn update_pair(state: &mut RegressionAccumulator, y: f64, x: f64) {
        state
            .update("regression", &Value::Float64(y), &Value::Float64(x))
            .expect("regression pair");
    }

    #[test]
    fn should_merge_finite_regression_partials() {
        // Arrange
        let mut left = accumulator("regr_slope");
        update_pair(&mut left, 2.0, 1.0);
        update_pair(&mut left, 4.0, 2.0);
        let mut right = accumulator("regr_slope");
        update_pair(&mut right, 6.0, 3.0);

        // Act
        left.merge(&right).expect("merge partial regression states");
        let result = left.finish();

        // Assert
        assert_eq!(result, Value::Float64(2.0));
    }

    #[test]
    fn should_reject_finite_overflow_when_merging_regression_sums() {
        // Arrange
        let mut left = accumulator("regr_slope");
        update_pair(&mut left, 0.0, f64::MAX);
        let mut right = accumulator("regr_slope");
        update_pair(&mut right, 0.0, f64::MAX);
        let mut left_y = accumulator("regr_slope");
        update_pair(&mut left_y, f64::MAX, 0.0);
        let mut right_y = accumulator("regr_slope");
        update_pair(&mut right_y, f64::MAX, 0.0);

        // Act
        let x_result = left.merge(&right);
        let y_result = left_y.merge(&right_y);

        // Assert
        assert!(matches!(
            x_result,
            Err(super::AggregateError::FloatInput(
                cassie_core::types::FloatInputError::Range
            ))
        ));
        assert!(matches!(
            y_result,
            Err(super::AggregateError::FloatInput(
                cassie_core::types::FloatInputError::Range
            ))
        ));
    }

    #[test]
    fn should_skip_a_regression_pair_when_either_input_is_null() {
        // Arrange
        let mut state = accumulator("regr_count");

        // Act
        state
            .update("regr_count", &Value::Float64(2.0), &Value::Null)
            .expect("null x input");
        state
            .update("regr_count", &Value::Null, &Value::Float64(1.0))
            .expect("null y input");

        // Assert
        assert_eq!(state.finish(), Value::Int64(0));
    }
}

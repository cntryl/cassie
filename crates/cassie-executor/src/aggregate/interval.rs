//! `sum(interval)` and `avg(interval)` accumulation.

use cassie_core::types::extended::temporal::{range_error, Interval};
use cassie_core::types::numeric::i64_to_f64;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;

use super::AggregateError;

/// An interval sum with its input count, for `sum` and `avg`.
#[derive(Clone, Copy, Debug)]
pub struct IntervalAggregate {
    sum: Interval,
    count: i64,
    average: bool,
}

fn overflow() -> AggregateError {
    AggregateError::TypeInput(range_error("interval out of range"))
}

impl IntervalAggregate {
    /// Creates an empty sum; `average` selects `avg` over `sum` at finish.
    #[must_use]
    pub fn new(average: bool) -> Self {
        Self {
            sum: Interval::default(),
            count: 0,
            average,
        }
    }

    /// Folds one interval input.
    ///
    /// # Errors
    /// Returns an out-of-range error when the interval total overflows.
    pub fn add(&mut self, value: &Interval) -> Result<(), AggregateError> {
        self.sum = self.sum.add(value).map_err(|_| overflow())?;
        self.count += 1;
        Ok(())
    }

    /// Appends another partition's sum and count.
    ///
    /// # Errors
    /// Returns an out-of-range error when the interval total overflows.
    pub fn merge(&mut self, other: &Self) -> Result<(), AggregateError> {
        self.sum = self.sum.add(&other.sum).map_err(|_| overflow())?;
        self.count += other.count;
        Ok(())
    }

    /// Produces the `sum` or `avg` result; NULL when no input was folded.
    ///
    /// # Errors
    /// Returns an out-of-range error when the result overflows.
    pub fn finish(self) -> Result<Value, AggregateError> {
        if self.count == 0 {
            return Ok(Value::Null);
        }
        if !self.average {
            return Ok(Value::Typed(TypedValue::Interval(self.sum)));
        }
        self.sum
            .div(i64_to_f64(self.count))
            .map(|value| Value::Typed(TypedValue::Interval(value)))
            .map_err(|_| overflow())
    }
}

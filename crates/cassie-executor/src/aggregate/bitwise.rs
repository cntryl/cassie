//! Mergeable transitions for the integer bitwise aggregate family.

use cassie_core::types::Value;

use super::AggregateError;

/// The bitwise operation an aggregate folds with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BitwiseOperation {
    /// `bit_and`.
    And,
    /// `bit_or`.
    Or,
    /// `bit_xor`.
    Xor,
}

/// Running bitwise fold over integer inputs.
#[derive(Clone)]
pub struct BitwiseState {
    operation: BitwiseOperation,
    value: Option<i64>,
}

impl BitwiseState {
    /// Creates an empty fold for `operation`.
    #[must_use]
    pub const fn new(operation: BitwiseOperation) -> Self {
        Self {
            operation,
            value: None,
        }
    }

    /// Folds one input. NULL is skipped; `function_name` labels the error.
    ///
    /// # Errors
    /// Returns a general error for any non-integer input.
    pub fn update(&mut self, function_name: &str, value: Value) -> Result<(), AggregateError> {
        match value {
            Value::Null => {}
            Value::Int64(value) => {
                self.value = Some(
                    self.value
                        .map_or(value, |current| self.operation.combine(current, value)),
                );
            }
            value => {
                return Err(AggregateError::General(format!(
                    "{function_name} aggregate received non-integer input {value:?}"
                )));
            }
        }
        Ok(())
    }

    /// Appends a later partition's fold.
    ///
    /// # Errors
    /// Returns a general error when the partitions use different operations.
    pub fn merge(&mut self, later: &Self) -> Result<(), AggregateError> {
        if self.operation != later.operation {
            return Err(AggregateError::General(
                "bitwise aggregate states have different operations".to_owned(),
            ));
        }
        if let Some(value) = later.value {
            self.value = Some(
                self.value
                    .map_or(value, |current| self.operation.combine(current, value)),
            );
        }
        Ok(())
    }

    /// Produces the fold result; NULL when no input was folded.
    #[must_use]
    pub fn finish(self) -> Value {
        self.value.map_or(Value::Null, Value::Int64)
    }
}

impl BitwiseOperation {
    const fn combine(self, left: i64, right: i64) -> i64 {
        match self {
            Self::And => left & right,
            Self::Or => left | right,
            Self::Xor => left ^ right,
        }
    }
}

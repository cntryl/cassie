//! Boolean aggregate transition and partial-state laws shared by row and typed paths.

use cassie_core::types::Value;

use super::AggregateError;

/// Running `bool_and` or `bool_or` fold.
#[derive(Clone)]
pub struct BooleanState {
    all: bool,
    value: Option<bool>,
}

impl BooleanState {
    /// Creates an empty fold: `all` selects `bool_and` over `bool_or`.
    #[must_use]
    pub const fn new(all: bool) -> Self {
        Self { all, value: None }
    }

    /// An empty fold with the same operation as this one.
    #[must_use]
    pub const fn empty_partial(&self) -> Self {
        Self {
            all: self.all,
            value: None,
        }
    }

    /// Folds one boolean input.
    pub fn update(&mut self, value: bool) {
        self.value = Some(self.value.map_or(value, |current| {
            if self.all {
                current && value
            } else {
                current || value
            }
        }));
    }

    /// Appends a later partition's fold.
    ///
    /// # Errors
    /// Returns a general error when the partitions use different operations.
    pub fn merge(&mut self, later: &Self) -> Result<(), AggregateError> {
        if self.all != later.all {
            return Err(AggregateError::General(
                "Boolean aggregate states have different operations".to_owned(),
            ));
        }
        if let Some(value) = later.value {
            self.update(value);
        }
        Ok(())
    }

    /// Produces the fold result; NULL when no input was folded.
    #[must_use]
    pub fn finish(self) -> Value {
        self.value.map_or(Value::Null, Value::Bool)
    }
}

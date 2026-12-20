//! Scalar-subquery bounds and cardinality, decided from plain values.

use cassie_core::types::Value;

/// The clause a bound subquery expression supplies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundClause {
    /// `LIMIT (SELECT ...)`.
    Limit,
    /// `OFFSET (SELECT ...)`.
    Offset,
}

impl BoundClause {
    /// The clause keyword used in diagnostics.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Limit => "LIMIT",
            Self::Offset => "OFFSET",
        }
    }

    /// The SQLSTATE reported for a negative value of this clause.
    #[must_use]
    pub const fn negative_sqlstate(self) -> &'static str {
        match self {
            Self::Limit => "2201W",
            Self::Offset => "2201X",
        }
    }
}

/// A bound subquery result that the clause cannot accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundError {
    /// The subquery produced a non-integer value.
    NotBigint(BoundClause),
    /// The subquery produced a negative integer.
    Negative(BoundClause),
}

/// Validates the value of a `LIMIT` or `OFFSET` subquery.
///
/// Returns `Ok(None)` for NULL (no bound) and `Ok(Some(value))` for a
/// non-negative integer.
///
/// # Errors
///
/// Returns [`BoundError::NotBigint`] for a non-integer value and
/// [`BoundError::Negative`] for a negative integer.
pub fn integer_bound(clause: BoundClause, value: &Value) -> Result<Option<i64>, BoundError> {
    match value {
        Value::Null => Ok(None),
        Value::Int64(value) if *value < 0 => Err(BoundError::Negative(clause)),
        Value::Int64(value) => Ok(Some(*value)),
        _ => Err(BoundError::NotBigint(clause)),
    }
}

/// Returns whether a single-row subquery produced more than one row.
#[must_use]
pub const fn violates_single_row(single_row: bool, row_count: usize) -> bool {
    single_row && row_count > 1
}

/// The limit already declared on a subquery plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitBound {
    /// No limit is declared.
    Absent,
    /// A limit that is known at planning time.
    Known(i64),
    /// A limit expression that is not a known integer.
    Unknown,
}

/// Returns the limit a single-row subquery should carry, or `None` to keep
/// the declared plan unchanged.
#[must_use]
pub fn single_row_limit(limit: LimitBound) -> Option<i64> {
    match limit {
        LimitBound::Absent => Some(2),
        LimitBound::Known(limit) => Some(limit.min(2)),
        LimitBound::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        integer_bound, single_row_limit, violates_single_row, BoundClause, BoundError, LimitBound,
    };
    use cassie_core::types::Value;

    #[test]
    fn should_map_null_to_no_bound() {
        // Arrange
        let value = Value::Null;

        // Act
        let bound = integer_bound(BoundClause::Limit, &value);

        // Assert
        assert_eq!(bound, Ok(None));
    }

    #[test]
    fn should_reject_a_negative_offset_with_its_sqlstate() {
        // Arrange
        let value = Value::Int64(-1);

        // Act
        let bound = integer_bound(BoundClause::Offset, &value);

        // Assert
        assert_eq!(bound, Err(BoundError::Negative(BoundClause::Offset)));
        assert_eq!(BoundClause::Offset.negative_sqlstate(), "2201X");
        assert_eq!(BoundClause::Limit.negative_sqlstate(), "2201W");
    }

    #[test]
    fn should_reject_a_text_bound_as_not_bigint() {
        // Arrange
        let value = Value::String("3".into());

        // Act
        let bound = integer_bound(BoundClause::Limit, &value);

        // Assert
        assert_eq!(bound, Err(BoundError::NotBigint(BoundClause::Limit)));
    }

    #[test]
    fn should_accept_zero_as_a_bound() {
        // Arrange
        let value = Value::Int64(0);

        // Act
        let bound = integer_bound(BoundClause::Offset, &value);

        // Assert
        assert_eq!(bound, Ok(Some(0)));
    }

    #[test]
    fn should_flag_only_single_row_results_with_more_than_one_row() {
        // Arrange
        // Act
        // Assert
        assert!(violates_single_row(true, 2));
        assert!(!violates_single_row(true, 1));
        assert!(!violates_single_row(false, 5));
    }

    #[test]
    fn should_cap_single_row_limits_at_two() {
        // Arrange
        // Act
        // Assert
        assert_eq!(single_row_limit(LimitBound::Absent), Some(2));
        assert_eq!(single_row_limit(LimitBound::Known(9)), Some(2));
        assert_eq!(single_row_limit(LimitBound::Known(1)), Some(1));
        assert_eq!(single_row_limit(LimitBound::Unknown), None);
    }
}

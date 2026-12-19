//! Eligibility of a unique index to serve as the key for concurrent refresh.

/// Returns whether a unique index can key a concurrent materialized refresh.
///
/// The index must be unique, a scalar index, have at least one field, and be
/// free of expressions and partial predicates.
#[must_use]
pub fn is_eligible_unique_index(
    unique: bool,
    scalar: bool,
    field_count: usize,
    expression_count: usize,
    has_predicate: bool,
) -> bool {
    unique && scalar && field_count > 0 && expression_count == 0 && !has_predicate
}

#[cfg(test)]
mod tests {
    use super::is_eligible_unique_index;

    #[test]
    fn should_accept_plain_unique_scalar_index() {
        // Arrange
        let (unique, scalar, fields, expressions, predicate) = (true, true, 1, 0, false);

        // Act
        let eligible = is_eligible_unique_index(unique, scalar, fields, expressions, predicate);

        // Assert
        assert!(eligible);
    }

    #[test]
    fn should_reject_index_with_predicate() {
        // Arrange
        let (unique, scalar, fields, expressions, predicate) = (true, true, 1, 0, true);

        // Act
        let eligible = is_eligible_unique_index(unique, scalar, fields, expressions, predicate);

        // Assert
        assert!(!eligible);
    }

    #[test]
    fn should_reject_non_unique_index() {
        // Arrange
        let (unique, scalar, fields, expressions, predicate) = (false, true, 1, 0, false);

        // Act
        let eligible = is_eligible_unique_index(unique, scalar, fields, expressions, predicate);

        // Assert
        assert!(!eligible);
    }
}

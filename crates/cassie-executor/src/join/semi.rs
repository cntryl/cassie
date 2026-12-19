//! `EXISTS` target relevance: whether only row existence matters.
//!
//! PostgreSQL's `simplify_EXISTS_query` discards a subquery's target list and
//! ordinary clauses when they cannot change whether a row exists.

/// The shape of a subquery's `LIMIT` clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitShape {
    /// No `LIMIT` clause.
    Absent,
    /// `LIMIT NULL`, which means no limit.
    Null,
    /// A constant integer `LIMIT`.
    Integer(i64),
    /// Any other `LIMIT` expression, which must be kept.
    Other,
}

/// The facts of a subquery that decide whether its target is irrelevant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExistsTargetFacts {
    /// Subtotal grouping (`ROLLUP`, `CUBE`, `GROUPING SETS`) is present.
    pub grouping_subtotal: bool,
    /// A set operation (`UNION`, ...) is present.
    pub set_operation: bool,
    /// A `HAVING` clause is present.
    pub having: bool,
    /// An `OFFSET` clause is present.
    pub offset: bool,
    /// The shape of the `LIMIT` clause.
    pub limit: LimitShape,
    /// A projection item can change the row count (aggregate or window).
    pub projection_changes_row_count: bool,
    /// An `ORDER BY` expression contains an aggregate.
    pub order_has_aggregate: bool,
}

impl ExistsTargetFacts {
    /// Returns whether only row existence matters, so the target list and the
    /// clauses that depend on it can be discarded.
    #[must_use]
    pub const fn target_is_irrelevant(self) -> bool {
        !self.grouping_subtotal
            && !self.set_operation
            && !self.having
            && !self.offset
            && limit_is_irrelevant(self.limit)
            && !self.projection_changes_row_count
            && !self.order_has_aggregate
    }
}

const fn limit_is_irrelevant(limit: LimitShape) -> bool {
    match limit {
        LimitShape::Absent | LimitShape::Null => true,
        LimitShape::Integer(value) => value > 0,
        LimitShape::Other => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{ExistsTargetFacts, LimitShape};

    const PLAIN: ExistsTargetFacts = ExistsTargetFacts {
        grouping_subtotal: false,
        set_operation: false,
        having: false,
        offset: false,
        limit: LimitShape::Absent,
        projection_changes_row_count: false,
        order_has_aggregate: false,
    };

    #[test]
    fn should_discard_the_target_of_a_plain_subquery() {
        // Arrange
        let facts = PLAIN;

        // Act
        let irrelevant = facts.target_is_irrelevant();

        // Assert
        assert!(irrelevant);
    }

    #[test]
    fn should_keep_the_target_when_offset_can_change_the_answer() {
        // Arrange
        let facts = ExistsTargetFacts {
            offset: true,
            ..PLAIN
        };

        // Act
        let irrelevant = facts.target_is_irrelevant();

        // Assert
        assert!(!irrelevant);
    }

    #[test]
    fn should_accept_a_positive_constant_limit_and_null_limit() {
        // Arrange
        let positive = ExistsTargetFacts {
            limit: LimitShape::Integer(3),
            ..PLAIN
        };
        let null = ExistsTargetFacts {
            limit: LimitShape::Null,
            ..PLAIN
        };

        // Act
        let positive_irrelevant = positive.target_is_irrelevant();
        let null_irrelevant = null.target_is_irrelevant();

        // Assert
        assert!(positive_irrelevant);
        assert!(null_irrelevant);
    }

    #[test]
    fn should_keep_the_target_for_a_zero_or_non_constant_limit() {
        // Arrange
        let zero = ExistsTargetFacts {
            limit: LimitShape::Integer(0),
            ..PLAIN
        };
        let other = ExistsTargetFacts {
            limit: LimitShape::Other,
            ..PLAIN
        };

        // Act
        let zero_irrelevant = zero.target_is_irrelevant();
        let other_irrelevant = other.target_is_irrelevant();

        // Assert
        assert!(!zero_irrelevant);
        assert!(!other_irrelevant);
    }

    #[test]
    fn should_keep_the_target_when_a_projection_or_order_aggregates() {
        // Arrange
        let windowed = ExistsTargetFacts {
            projection_changes_row_count: true,
            ..PLAIN
        };
        let ordered = ExistsTargetFacts {
            order_has_aggregate: true,
            ..PLAIN
        };

        // Act
        let windowed_irrelevant = windowed.target_is_irrelevant();
        let ordered_irrelevant = ordered.target_is_irrelevant();

        // Assert
        assert!(!windowed_irrelevant);
        assert!(!ordered_irrelevant);
    }
}

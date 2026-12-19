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
    /// The shape of the `LIMIT` clause.
    pub limit: LimitShape,
    flags: u8,
}

impl ExistsTargetFacts {
    const GROUPING_SUBTOTAL: u8 = 1 << 0;
    const SET_OPERATION: u8 = 1 << 1;
    const HAVING: u8 = 1 << 2;
    const OFFSET: u8 = 1 << 3;
    const PROJECTION_CHANGES_ROW_COUNT: u8 = 1 << 4;
    const ORDER_HAS_AGGREGATE: u8 = 1 << 5;

    #[must_use]
    pub const fn plain() -> Self {
        Self {
            limit: LimitShape::Absent,
            flags: 0,
        }
    }

    #[must_use]
    pub const fn with_grouping_subtotal(mut self) -> Self {
        self.flags |= Self::GROUPING_SUBTOTAL;
        self
    }

    #[must_use]
    pub const fn with_set_operation(mut self) -> Self {
        self.flags |= Self::SET_OPERATION;
        self
    }

    #[must_use]
    pub const fn with_having(mut self) -> Self {
        self.flags |= Self::HAVING;
        self
    }

    #[must_use]
    pub const fn with_offset(mut self) -> Self {
        self.flags |= Self::OFFSET;
        self
    }

    #[must_use]
    pub const fn with_limit(mut self, limit: LimitShape) -> Self {
        self.limit = limit;
        self
    }

    #[must_use]
    pub const fn with_projection_changes_row_count(mut self) -> Self {
        self.flags |= Self::PROJECTION_CHANGES_ROW_COUNT;
        self
    }

    #[must_use]
    pub const fn with_order_has_aggregate(mut self) -> Self {
        self.flags |= Self::ORDER_HAS_AGGREGATE;
        self
    }

    /// Returns whether only row existence matters, so the target list and the
    /// clauses that depend on it can be discarded.
    #[must_use]
    pub const fn target_is_irrelevant(self) -> bool {
        self.flags & Self::GROUPING_SUBTOTAL == 0
            && self.flags & Self::SET_OPERATION == 0
            && self.flags & Self::HAVING == 0
            && self.flags & Self::OFFSET == 0
            && limit_is_irrelevant(self.limit)
            && self.flags & Self::PROJECTION_CHANGES_ROW_COUNT == 0
            && self.flags & Self::ORDER_HAS_AGGREGATE == 0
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

    const PLAIN: ExistsTargetFacts = ExistsTargetFacts::plain();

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
        let facts = PLAIN.with_offset();

        // Act
        let irrelevant = facts.target_is_irrelevant();

        // Assert
        assert!(!irrelevant);
    }

    #[test]
    fn should_accept_a_positive_constant_limit() {
        // Arrange
        let positive = PLAIN.with_limit(LimitShape::Integer(3));

        // Act
        let positive_irrelevant = positive.target_is_irrelevant();

        // Assert
        assert!(positive_irrelevant);
    }

    #[test]
    fn should_accept_a_null_limit() {
        // Arrange
        let null = PLAIN.with_limit(LimitShape::Null);

        // Act
        let null_irrelevant = null.target_is_irrelevant();

        // Assert
        assert!(null_irrelevant);
    }

    #[test]
    fn should_keep_the_target_for_a_zero_or_non_constant_limit() {
        // Arrange
        let zero = PLAIN.with_limit(LimitShape::Integer(0));
        let other = PLAIN.with_limit(LimitShape::Other);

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
        let windowed = PLAIN.with_projection_changes_row_count();
        let ordered = PLAIN.with_order_has_aggregate();

        // Act
        let windowed_irrelevant = windowed.target_is_irrelevant();
        let ordered_irrelevant = ordered.target_is_irrelevant();

        // Assert
        assert!(!windowed_irrelevant);
        assert!(!ordered_irrelevant);
    }
}

//! Rollup definitions, incremental refresh and scheduled retention policy.
pub mod projections;
pub mod retention;
pub mod rollup_expression;
pub mod rollups;

#[cfg(test)]
mod tests {
    use super::rollup_expression::canonical_filter_expression;
    use cassie_sql::ast::Expr;

    #[test]
    fn should_preserve_quoted_text_in_rollup_predicates() {
        // Arrange
        let value = Expr::<()>::StringLiteral("a'b".into());

        // Act
        let sql = canonical_filter_expression(&value).expect("format filter");

        // Assert
        assert_eq!(sql, "'a''b'");
    }
}

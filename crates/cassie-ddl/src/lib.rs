//! Constraint lifecycle, foreign-key references and stored SQL rewrites.

pub mod constraint_lifecycle;
pub mod domain_view_text;
pub mod enum_view_text;
pub mod lifecycle;
pub mod sql_text_tokens;

#[cfg(test)]
mod tests {
    use super::domain_view_text::rewrite_cast_targets;

    #[test]
    fn should_rewrite_cast_target_without_changing_literal_text() {
        // Arrange
        let sql = "SELECT 'x::old', y::old";

        // Act
        let rewritten =
            rewrite_cast_targets(sql, &|name| (name == "old").then(|| "new".to_owned()));

        // Assert
        assert_eq!(rewritten.as_deref(), Some("SELECT 'x::old', y::new"));
    }
}

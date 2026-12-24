use super::rename_expression_column;
use crate::sql::ast::Expr;

#[test]
fn should_keep_the_qualifier_of_a_quoted_column_reference_on_rename() {
    for (reference, current_key, next, expected) in [
        (
            "excluded.\"Mail\"",
            "\"Mail\"",
            "eMail",
            "excluded.\"eMail\"",
        ),
        ("ci.mail", "mail", "Mail 2", "ci.\"Mail 2\""),
        ("public.ci.mail", "mail", "address", "public.ci.address"),
        ("mail", "mail", "eMail", "\"eMail\""),
        (
            "excluded.\"a\"\"b\"",
            "\"a\"\"b\"",
            "plain",
            "excluded.plain",
        ),
    ] {
        // Arrange
        let mut expression = Expr::Column(reference.to_owned());

        // Act
        rename_expression_column(&mut expression, current_key, next);

        // Assert
        let Expr::Column(renamed) = expression else {
            panic!("column expected");
        };
        assert_eq!(renamed, expected, "{reference}");
    }
}

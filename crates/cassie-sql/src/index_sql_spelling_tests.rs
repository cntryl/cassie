use super::expression_in_sql;
use crate::ast::{BinaryOp, Expr};
use std::borrow::Cow;

fn stored(column: &str) -> String {
    let condition: Expr = Expr::Binary {
        left: Box::new(Expr::Column(column.to_owned())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::StringLiteral("\"Column\":\"X\"".to_owned())),
    };
    serde_json::to_string(&condition).expect("a stored expression")
}

#[test]
fn should_name_a_stored_column_as_a_statement_does() {
    // Arrange
    let cases = [
        ("mail", "mail"),
        ("mail_2", "mail_2"),
        ("Mail", "\"Mail\""),
        ("user mail", "\"user mail\""),
        ("a\"b", "\"a\"\"b\""),
        ("a.b", "\"a.b\""),
    ];

    for (column, reference) in cases {
        // Act
        let spelled = expression_in_sql(&stored(column)).into_owned();

        // Assert
        assert_eq!(spelled, stored(reference), "{column}");
    }
}

#[test]
fn should_not_decode_an_expression_whose_names_are_their_own_keys() {
    // Arrange
    let stored = r#"{"IsNull":{"expr":{"Column":"mail"},"negated":false}}"#;

    // Act
    let spelled = expression_in_sql(stored);

    // Assert
    assert!(matches!(spelled, Cow::Borrowed(same) if same == stored));
}

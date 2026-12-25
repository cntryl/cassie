use cassie_binder::ast::Expr;
use cassie_binder::{check_comparison, definition_guard, parser};
use cassie_catalog::catalog::{ConstraintCheck, ConstraintOperator};
use cassie_runtime::CassieError;
use serde_json::json;

const NULL_SAFE: &str = "n IS NOT DISTINCT FROM 7";

pub fn parsed_cases(refuses: bool) -> [(Expr, Option<&'static str>); 4] {
    let cases = if refuses {
        [
            ("LOWER(label) FILTER (WHERE TRUE)", Some("42809")),
            ("LOWER(DISTINCT label)", Some("42809")),
            ("UPPER(label) FILTER (WHERE FALSE)", Some("42809")),
            ("UPPER(DISTINCT label)", Some("42809")),
        ]
    } else {
        [
            ("LOWER(ALL label)", None),
            ("COALESCE(n, 0) + 1", None),
            (NULL_SAFE, None),
            ("CASE WHEN n > 0 THEN n ELSE 0 END", None),
        ]
    };
    cases.map(|(sql, expected)| {
        (
            parser::parse_expression(sql).expect("parsed definition"),
            expected,
        )
    })
}

pub fn should_admit_only_supported_parsed_expressions(cases: &[(Expr, Option<&'static str>)]) {
    for (expression, expected) in cases {
        // Arrange
        let expected = *expected;
        // Act
        let actual = definition_guard::expression(expression);
        // Assert
        assert_eq!(
            actual.err().map(|error| error.descriptor().sql_state),
            expected
        );
    }
}

pub fn check_cases() -> [(ConstraintCheck, bool); 4] {
    [
        ("CAST(n AS BIGINT) IS NOT DISTINCT FROM 7", json!(7), true),
        (
            "CAST(other AS BIGINT) IS NOT DISTINCT FROM 7",
            json!(7),
            false,
        ),
        ("CAST(n AS BIGINT) IS NOT DISTINCT FROM 8", json!(7), false),
        (
            "CAST(n AS TIMESTAMPTZ) IS NOT DISTINCT FROM '2024-01-01 10:00:00+00'",
            json!("2024-01-01 10:00:00+00"),
            true,
        ),
    ]
    .map(|(sql, value, expected)| {
        (
            ConstraintCheck {
                field: "n".to_owned(),
                field_cast: None,
                value_cast: None,
                operator: ConstraintOperator::IsNotDistinctFrom,
                value,
                bound_expression: Some(Box::new(
                    parser::parse_expression(sql).expect("CHECK expression"),
                )),
            },
            expected,
        )
    })
}

pub fn should_admit_only_the_recorded_check_field_operator_and_literal(
    cases: &[(ConstraintCheck, bool)],
) {
    for (check, expected) in cases {
        // Arrange
        let expected = *expected;
        // Act
        let actual = check_comparison::validate(check);
        // Assert
        match (expected, actual) {
            (true, Ok(())) => {}
            (false, Err(CassieError::Unsupported(message))) => {
                assert_eq!(
                    message,
                    "versioned CHECK requires its bound simple field/literal comparison"
                );
            }
            (expected, actual) => panic!("expected accepted={expected}, got {actual:?}"),
        }
    }
}

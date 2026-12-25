//! Engine diagnostics for the persisted CHECK shape.

use cassie_catalog::catalog::ConstraintCheck;
use cassie_runtime::CassieError;
pub use cassie_sql::definition_guard::{field_type, literal};

/// Validates a persisted simple constraint comparison shape.
///
/// # Errors
/// Returns a persisted-syntax `CassieError` when the shape is unsupported.
pub fn validate(check: &ConstraintCheck) -> Result<(), CassieError> {
    cassie_sql::definition_guard::validate(check).map_err(crate::definition_guard::definition_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Expr;
    use cassie_catalog::catalog::ConstraintOperator;
    use cassie_core::types::DataType;
    use cassie_sql::definition_guard::exact_eq;
    #[test]
    fn should_reject_shapes_outside_the_prepared_simple_comparison() {
        // Arrange
        let cases = [
            ("CAST(n AS BIGINT) IS NOT DISTINCT FROM 7", true),
            ("CAST(m AS BIGINT) IS NOT DISTINCT FROM 7", false),
            ("CAST(n AS BIGINT) IS NOT DISTINCT FROM 8", false),
            ("CAST(n AS BIGINT) IS DISTINCT FROM 7", false),
            ("ABS(n) IS NOT DISTINCT FROM 7", false),
            ("CAST(n+1 AS BIGINT) IS NOT DISTINCT FROM 7", false),
            ("CAST(n AS BIGINT) IS NOT DISTINCT FROM ABS(7)", false),
        ];
        for (sql, accepted) in cases {
            let check = ConstraintCheck {
                field: "n".into(),
                field_cast: None,
                value_cast: None,
                operator: ConstraintOperator::IsNotDistinctFrom,
                value: 7.into(),
                bound_expression: Some(Box::new(
                    crate::parser::parse_expression(sql).expect("expression"),
                )),
            };
            // Act
            let result = validate(&check);
            // Assert
            assert_eq!(result.is_ok(), accepted, "{sql}: {result:?}");
        }
    }
    #[test]
    fn should_distinguish_cast_provenance_in_check_metadata_identity() {
        // Arrange
        let left = crate::parser::parse_expression("CAST(n AS BIGINT) IS NOT DISTINCT FROM 7")
            .expect("simple check");
        let mut right = left.clone();
        let Expr::Binary { left: operand, .. } = &mut right else {
            panic!("comparison");
        };
        let Expr::Cast { source_type, .. } = operand.as_mut() else {
            panic!("cast");
        };
        *source_type = Some(DataType::Float);
        // Act
        let unchanged = exact_eq(&left, &left.clone());
        let altered = exact_eq(&left, &right);
        // Assert
        assert!(unchanged);
        assert!(!altered);
    }
}

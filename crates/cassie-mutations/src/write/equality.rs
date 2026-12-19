//! Equality-predicate shape analysis for keyed UPDATE and DELETE row lookup.

use cassie_sql::ast::{BinaryOp, Expr};

/// Flatten a conjunction (`a AND b AND ...`) into its leaf predicates, in order.
pub fn collect_conjuncts<'a, A>(expr: &'a Expr<A>, conjuncts: &mut Vec<&'a Expr<A>>) {
    if let Expr::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr
    {
        collect_conjuncts(left, conjuncts);
        collect_conjuncts(right, conjuncts);
    } else {
        conjuncts.push(expr);
    }
}

/// Borrow the column name and the other operand of `column = value` in either order.
#[must_use]
pub fn equality_parts<A>(expr: &Expr<A>) -> Option<(&str, &Expr<A>)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expr
    else {
        return None;
    };
    let ((Expr::Column(field), literal) | (literal, Expr::Column(field))) =
        (left.as_ref(), right.as_ref())
    else {
        return None;
    };
    Some((field.as_str(), literal))
}

/// Read `column = literal` as a column name and a non-NULL JSON value.
///
/// `literal_value` evaluates the non-column operand to its JSON value, or
/// `None` when the operand is not a constant the caller can resolve.
#[must_use]
pub fn column_equality<'a, A>(
    expr: &'a Expr<A>,
    literal_value: impl FnOnce(&Expr<A>) -> Option<serde_json::Value>,
) -> Option<(&'a str, serde_json::Value)> {
    let (field, literal) = equality_parts(expr)?;
    let value = literal_value(literal)?;
    (!value.is_null()).then_some((field, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_flatten_nested_conjunctions_in_order() {
        // Arrange
        let expr: Expr = Expr::Binary {
            left: Box::new(Expr::Binary {
                left: Box::new(Expr::<()>::Column("a".to_string())),
                op: BinaryOp::And,
                right: Box::new(Expr::<()>::Column("b".to_string())),
            }),
            op: BinaryOp::And,
            right: Box::new(Expr::<()>::Column("c".to_string())),
        };
        let mut conjuncts = Vec::new();

        // Act
        collect_conjuncts(&expr, &mut conjuncts);

        // Assert
        let names: Vec<&str> = conjuncts
            .iter()
            .filter_map(|expr| match expr {
                Expr::Column(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["a", "b", "c"]);
    }

    #[test]
    fn should_reject_null_equality_value() {
        // Arrange
        let expr: Expr = Expr::Binary {
            left: Box::new(Expr::<()>::Column("id".to_string())),
            op: BinaryOp::Eq,
            right: Box::new(Expr::<()>::Column("other".to_string())),
        };

        // Act
        let parts = column_equality(&expr, |_| Some(serde_json::Value::Null));

        // Assert
        assert_eq!(parts, None);
    }
}

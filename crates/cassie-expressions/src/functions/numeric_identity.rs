//! Preserve unimplemented NUMERIC identity at selected FLOAT8 boundaries.
use cassie_core::types::DataType;
use cassie_sql::ast::{CastIdentity, Expr};

/// Reports whether an expression contains an unselected numeric cast.
#[must_use]
pub fn has_unselected_numeric<A>(expression: &Expr<A>) -> bool {
    expression.any_descendant_or_self(&mut |node| {
        matches!(
            node,
            Expr::Cast {
                identity: CastIdentity::Numeric,
                ..
            }
        )
    }) || uncast_literal(expression)
}
fn uncast_literal<A>(expression: &Expr<A>) -> bool {
    if matches!(
        expression,
        Expr::Cast {
            data_type: DataType::Float,
            identity: CastIdentity::Scalar,
            ..
        }
    ) {
        return false;
    }
    if matches!(expression, Expr::NumberLiteral(_)) {
        return true;
    }
    let mut pending = false;
    expression.for_each_child(|child| pending |= uncast_literal(child));
    pending
}

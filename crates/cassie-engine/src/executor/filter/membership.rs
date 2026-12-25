//! `IN (...)` and `BETWEEN` predicates with SQL three-valued results.
use super::{
    binary_expr, bool_to_predicate, eq_value, eval_scalar_with_context, extended_ops, ordered_cmp,
    EvalContext, Expr, PredicateResult, QueryError, RowAccess, ScalarValue,
};

pub(super) fn eval_in_list_expr<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    values: &[Expr],
    negated: bool,
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    let left = eval_scalar_with_context(row, expr, context)?;
    let controls = binary_expr::execution_controls(context);
    let mut result = PredicateResult::False;
    for value in values {
        let equal = match super::composite_cast::constructor_equality(row, expr, value, context)? {
            Some(ScalarValue::Bool(equal)) => Some(equal),
            Some(_) => None,
            None => {
                let right = eval_scalar_with_context(row, value, context)?;
                let ordering = if matches!(
                    (&left, &right),
                    (ScalarValue::Array(_), ScalarValue::Array(_))
                ) {
                    binary_expr::compare_array_operands(
                        row,
                        (expr, &left),
                        (value, &right),
                        context,
                    )?
                } else {
                    extended_ops::compare_records(&left, &right, controls)?
                };
                ordering
                    .map(std::cmp::Ordering::is_eq)
                    .or_else(|| eq_value(&left, &right, controls))
            }
        };
        result = match equal {
            Some(true) => PredicateResult::True,
            None if matches!(result, PredicateResult::False) => PredicateResult::Unknown,
            Some(false) | None => result,
        };
        if result.is_true() {
            break;
        }
    }
    if negated {
        Ok(result.not().into_scalar())
    } else {
        Ok(result.into_scalar())
    }
}

pub(super) fn eval_between_expr<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    low: &Expr,
    high: &Expr,
    negated: bool,
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    let value = eval_scalar_with_context(row, expr, context)?;
    let low_value = eval_scalar_with_context(row, low, context)?;
    let high_value = eval_scalar_with_context(row, high, context)?;
    let controls = binary_expr::execution_controls(context);
    let low_order =
        binary_expr::compare_array_operands(row, (expr, &value), (low, &low_value), context)?
            .or(extended_ops::compare_records(&value, &low_value, controls)?);
    let high_order =
        binary_expr::compare_array_operands(row, (expr, &value), (high, &high_value), context)?.or(
            extended_ops::compare_records(&value, &high_value, controls)?,
        );
    let in_range = low_order
        .map(|ordering| !ordering.is_lt())
        .or_else(|| ordered_cmp(&value, &low_value, controls, |ordering| !ordering.is_lt()))
        .map_or(PredicateResult::Unknown, bool_to_predicate)
        .and(
            high_order
                .map(|ordering| !ordering.is_gt())
                .or_else(|| {
                    ordered_cmp(&value, &high_value, controls, |ordering| !ordering.is_gt())
                })
                .map_or(PredicateResult::Unknown, bool_to_predicate),
        );
    if negated {
        Ok(in_range.not().into_scalar())
    } else {
        Ok(in_range.into_scalar())
    }
}

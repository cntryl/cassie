//! `LIMIT (SELECT ...)` and `OFFSET (SELECT ...)`: PostgreSQL evaluates the
//! bound once, before reading the source, as an integer.
use super::{filter, resolve_exists_expr, ExistsResolutionContext, Expr, LogicalPlan, QueryError};
use crate::types::{ColumnName, Value};
use cassie_executor::join::subquery_cardinality::{integer_bound, BoundClause, BoundError};

pub(super) fn fold(
    context: &ExistsResolutionContext<'_>,
    plan: &mut LogicalPlan,
) -> Result<(), QueryError> {
    plan.limit = bound(context, plan.limit.take(), BoundClause::Limit)?;
    plan.offset = bound(context, plan.offset.take(), BoundClause::Offset)?;
    Ok(())
}

fn bound(
    context: &ExistsResolutionContext<'_>,
    bound: Option<Expr>,
    clause: BoundClause,
) -> Result<Option<Expr>, QueryError> {
    let Some(expr) = bound else {
        return Ok(None);
    };
    if !expr.contains_subquery() {
        return Ok(Some(expr));
    }
    let resolved = resolve_exists_expr(context, &expr)?;
    let value = filter::evaluate_expr_value(
        &Vec::<(ColumnName, Value)>::new(),
        &resolved,
        context.params,
        None,
        context.user_functions,
        context.session,
        None,
    )?;
    match integer_bound(clause, &value) {
        Ok(Some(value)) => Ok(Some(Expr::IntegerLiteral(value))),
        Ok(None) => Ok(None),
        Err(error) => Err(bound_error(error)),
    }
}

fn bound_error(error: BoundError) -> QueryError {
    match error {
        BoundError::NotBigint(clause) => type_error(clause.name()),
        BoundError::Negative(clause) => {
            cassie_runtime::CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
                clause.negative_sqlstate(),
                format!("{} must not be negative", clause.name()),
            )))
            .into()
        }
    }
}

fn type_error(clause: &str) -> QueryError {
    cassie_runtime::CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
        "42804",
        format!("argument of {clause} must be type bigint"),
    )))
    .into()
}

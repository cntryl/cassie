//! Classify each SELECT EXISTS through the existing binder's scope rules.
use super::{
    check_timeout, ExistsResolutionContext, Expr, HashSet, QueryError, QuerySource, SelectItem,
};

mod admission;
mod ancestor;
mod rows;
mod scope;
pub(super) use scope::Scope;

pub(super) use rows::{outer_row, project};

pub(super) fn contains(projection: &[SelectItem]) -> bool {
    projection.iter().any(|item| match item {
        SelectItem::Expr { expr, .. } => super::exists_correlated::contains_exists(expr),
        SelectItem::Function { function, .. } => function
            .args
            .iter()
            .any(super::exists_correlated::contains_exists),
        _ => false,
    })
}

pub(super) fn contains_routine_subquery(
    projection: &[SelectItem],
    user_functions: &std::collections::HashMap<String, super::FunctionMeta>,
) -> bool {
    projection.iter().any(|item| match item {
        SelectItem::Expr { expr, .. } => {
            super::exists_correlated::contains_exists_or_routine_subquery(expr, user_functions)
        }
        SelectItem::Function { function, .. } => {
            super::filter::function_contains_routine_subquery(function, user_functions)
        }
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(&function.partition_by)
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(|expr| {
                super::exists_correlated::contains_exists_or_routine_subquery(expr, user_functions)
            }),
        _ => false,
    })
}

pub(super) fn reserve_clone(
    value: &impl serde::Serialize,
    context: &ExistsResolutionContext<'_>,
) -> Result<cassie_runtime::controls::QueryMemoryReservation, QueryError> {
    Ok(admission::reserve_clone(value, context.controls)?)
}

pub(super) fn resolve_item(
    context: &ExistsResolutionContext<'_>,
    source: &QuerySource,
    item: &mut SelectItem,
    scope: &mut Option<Scope>,
) -> Result<(), QueryError> {
    let mut resolve = |expr: &mut Expr| {
        *expr = classify(context, source, expr, scope)?;
        Ok::<_, QueryError>(())
    };
    match item {
        SelectItem::Expr { expr, .. } => resolve(expr)?,
        SelectItem::Function { function, .. } => {
            for argument in function.expressions_mut() {
                resolve(argument)?;
            }
        }
        SelectItem::WindowFunction { function, .. } => {
            for argument in function
                .args
                .iter_mut()
                .chain(function.filter.as_deref_mut())
                .chain(&mut function.partition_by)
            {
                resolve(argument)?;
            }
            for order in &mut function.order_by {
                resolve(&mut order.expr)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn classify(
    context: &ExistsResolutionContext<'_>,
    source: &QuerySource,
    expr: &Expr,
    scope: &mut Option<Scope>,
) -> Result<Expr, QueryError> {
    check_timeout(context.controls)?;
    if let Some(statement) = expr.subquery_statement() {
        let independent = ExistsResolutionContext {
            outer_row: None,
            ..*context
        };
        match super::dispatch::build_exists_logical_plan(&independent, statement) {
            Ok(_) => {
                if !ancestor::contains_nested(statement) {
                    return super::resolve_exists_expr(context, expr);
                }
                if scope.is_none() {
                    *scope = Some(scope::Scope::new(context, source)?);
                }
                let fields = &scope.as_ref().expect("admitted enclosing scope").fields;
                if ancestor::references(context, statement, fields)?
                    || takes_enclosing_name(context, statement, fields)?
                {
                    return Ok(expr.clone());
                }
                return super::resolve_exists_expr(context, expr);
            }
            Err(_) => {
                check_timeout(context.controls)?;
                if scope.is_none() {
                    *scope = Some(scope::Scope::new(context, source)?);
                }
                let fields = &scope.as_ref().expect("admitted enclosing scope").fields;
                return match super::dispatch::build_exists_logical_plan_with_fields(
                    context, statement, fields,
                ) {
                    Ok(_) => Ok(expr.clone()),
                    // Next to an aggregate, a column of the outer row is only
                    // valid as the constant that it is there.
                    Err(_)
                        if super::subquery_runs::binds_with_values(context, statement, fields) =>
                    {
                        Ok(expr.clone())
                    }
                    // Without the columns around it, the query fails on the first
                    // of them, whatever else is wrong with it.
                    Err(error) => Err(error),
                };
            }
        }
    }
    let mut failure = None;
    let resolved = expr.map_children(|child| match classify(context, source, child, scope) {
        Ok(resolved) => resolved,
        Err(error) => {
            failure = Some(error);
            child.clone()
        }
    });
    failure.map_or(Ok(resolved), Err)
}

/// Whether a name that no level of `statement` has is a column of the rows
/// around it. `ancestor::references` tells this for qualified names only.
fn takes_enclosing_name(
    context: &ExistsResolutionContext<'_>,
    statement: &crate::sql::ast::ParsedStatement,
    fields: &HashSet<String>,
) -> Result<bool, QueryError> {
    let names = super::subquery_runs::outer_names(context, statement)?.unwrap_or_default();
    Ok(names.iter().any(|name| {
        crate::sql::ColumnIdentifierPath::parse(name)
            .is_ok_and(|path| fields.contains(&path.lookup_key()))
    }))
}

//! Bare names of relations, which stand for their rows.

use super::{Catalog, CteScope, Expr, Namespace, QuerySource, SelectItem, SelectStatement};
use crate::sql::ast::RowComparisonOp;
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;
use std::collections::HashSet;

/// Whether `select` uses the name of one of its relations as a value. A column
/// can still have that name.
pub(super) fn may_be_in(select: &SelectStatement) -> bool {
    let mut names = Vec::new();
    collect_names(&select.source, &mut names);
    !names.is_empty()
        && expressions(select)
            .chain(join_conditions(&select.source))
            .any(|expr| names_one(expr, &names))
        || select
            .projection
            .iter()
            .any(|item| matches!(item, SelectItem::Column { name, .. } if names.contains(name)))
}

fn names_one(expr: &Expr, names: &[String]) -> bool {
    expr.any_descendant_or_self(&mut |node| {
        matches!(node, Expr::Column(name)
            if names.iter().any(|known| name.strip_suffix(".*").unwrap_or(name) == known))
    })
}

fn join_conditions(source: &QuerySource) -> Vec<&Expr> {
    match source {
        QuerySource::Join {
            left, right, on, ..
        } => {
            let mut conditions = join_conditions(left);
            conditions.extend(join_conditions(right));
            conditions.push(on);
            conditions
        }
        QuerySource::TableSample { source, .. } => join_conditions(source),
        _ => Vec::new(),
    }
}

/// Reads the rows of relations in the condition of a join whose relations have
/// no alias. A join with an alias reads them with its other names.
pub(in crate::sql::binder) fn lower_join_condition(
    source: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    outer_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let mut names = Vec::new();
    collect_names(source, &mut names);
    if super::has_alias(source)
        || !matches!(&*source, QuerySource::Join { on, .. } if names_one(on, &names))
    {
        return Ok(());
    }
    let mut spaces = Vec::new();
    super::condition_namespaces(source, catalog, scope, &mut spaces)?;
    let is_row = |name: &str| cassie_binder::aliases::is_relation_row(name, &spaces, outer_fields);
    if let QuerySource::Join { on, .. } = source {
        if on.any_descendant_or_self(&mut |node| matches!(node, Expr::Column(name) if is_row(name)))
        {
            refuse_missing_rows(on, &spaces, outer_fields)?;
            super::rewrite_with_outer(on, &spaces, false, outer_fields)?;
        }
    }
    Ok(())
}

/// Refuses a comparison, in the condition of a join, of the row of a derived
/// table that a join within it may not find.
pub(super) fn refuse_missing_rows(
    on: &Expr,
    spaces: &[Namespace],
    outer_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let missing = |side: &Expr| {
        matches!(side, Expr::Column(name)
            if cassie_binder::aliases::may_miss_row(name, spaces)
                && cassie_binder::aliases::is_relation_row(name, spaces, outer_fields))
    };
    let compares = on.any_descendant_or_self(&mut |node| {
        matches!(node, Expr::Binary { left, op, right }
            if RowComparisonOp::from_binary(op).is_some() && (missing(left) || missing(right)))
    });
    if compares {
        return Err(CassieError::Unsupported(
            "comparing, in a join condition, a row that a join within it may not find".into(),
        ));
    }
    Ok(())
}

/// Refuses `ROW(relation.*)`, which spreads the columns of the relation.
fn refuse_spread_rows(select: &SelectStatement, spaces: &[Namespace]) -> Result<(), CassieError> {
    let spreads = |function: &crate::sql::ast::FunctionCall| {
        function
            .name
            .eq_ignore_ascii_case(crate::sql::ast::ROW_CONSTRUCTOR_FUNCTION)
            && function.args.iter().any(|argument| {
                matches!(argument, Expr::Column(name)
                    if cassie_binder::aliases::relation_star(name, spaces).is_some())
            })
    };
    let in_items = select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Function { function, .. } if spreads(function)));
    let in_expressions = expressions(select).any(|expr| {
        expr.any_descendant_or_self(
            &mut |node| matches!(node, Expr::Function(function) if spreads(function)),
        )
    });
    if in_items || in_expressions {
        return Err(CassieError::Unsupported(
            "ROW(relation.*) over more than one relation".into(),
        ));
    }
    Ok(())
}

/// Makes expressions of the items of `select` that are rows of `spaces`.
/// False when no value of `select` is such a row.
///
/// # Errors
/// Refuses a row constructor over all columns of a relation.
pub(super) fn select_from(
    select: &mut SelectStatement,
    spaces: &[Namespace],
    outer_fields: &HashSet<String>,
) -> Result<bool, CassieError> {
    refuse_spread_rows(select, spaces)?;
    let is_row = |name: &str| cassie_binder::aliases::is_relation_row(name, spaces, outer_fields);
    let mut found = expressions(select).any(|expr| {
        expr.any_descendant_or_self(&mut |node| {
            matches!(node, Expr::Column(name) if is_row(name)
                || cassie_binder::aliases::relation_star(name, spaces).is_some())
        })
    });
    for item in &mut select.projection {
        if let SelectItem::Column { name, alias } = item {
            if is_row(name) {
                found = true;
                let output = alias.take().unwrap_or_else(|| name.clone());
                *item = SelectItem::Expr {
                    expr: Expr::Column(std::mem::take(name)),
                    alias: Some(output),
                };
            }
        }
    }
    Ok(found)
}

/// Puts the output expression in the place of a grouped name that is both an
/// output of `select` and the name of a relation: the output has precedence.
pub(super) fn rename_grouped_outputs(
    select: &mut SelectStatement,
    spaces: &[Namespace],
    outer_fields: &HashSet<String>,
    outputs: &HashSet<String>,
) -> Result<(), CassieError> {
    let projection = &select.projection;
    for expr in select.group_by.iter_mut().chain(&mut select.distinct_on) {
        let Expr::Column(name) = &*expr else {
            continue;
        };
        if !cassie_binder::aliases::is_relation_row(name, spaces, outer_fields)
            || !outputs.contains(&ColumnIdentifierPath::reference_field_key(name))
        {
            continue;
        }
        let named = projection.iter().find_map(|item| match item {
            SelectItem::Column {
                name: column,
                alias: Some(alias),
            } if alias == name => Some(Expr::Column(column.clone())),
            SelectItem::Expr {
                expr,
                alias: Some(alias),
            } if alias == name => Some(expr.clone()),
            _ => None,
        });
        *expr = named.ok_or_else(|| {
            CassieError::Unsupported(format!(
                "grouping by the output '{name}', which has the name of a relation"
            ))
        })?;
    }
    Ok(())
}

fn expressions(select: &SelectStatement) -> impl Iterator<Item = &Expr> {
    let of_items = select.projection.iter().flat_map(|item| {
        let (expr, function, window) = match item {
            SelectItem::Expr { expr, .. } => (Some(expr), None, None),
            SelectItem::Function { function, .. } => (None, Some(function), None),
            SelectItem::WindowFunction { function, .. } => (None, None, Some(function)),
            SelectItem::Wildcard | SelectItem::Column { .. } => (None, None, None),
        };
        expr.into_iter()
            .chain(
                function
                    .into_iter()
                    .flat_map(crate::sql::ast::FunctionCall::expressions),
            )
            .chain(
                window
                    .into_iter()
                    .flat_map(crate::sql::functions::window_inputs),
            )
    });
    of_items
        .chain(&select.filter)
        .chain(&select.group_by)
        .chain(&select.having)
        .chain(&select.distinct_on)
        .chain(select.order.iter().map(|order| &order.expr))
}

fn collect_names(source: &QuerySource, names: &mut Vec<String>) {
    match source {
        QuerySource::Aliased { alias, .. }
        | QuerySource::Subquery { alias, .. }
        | QuerySource::TableFunction { name: alias, .. }
        | QuerySource::Cte(alias) => names.push(alias.clone()),
        QuerySource::Collection(path) => names.extend(
            ColumnIdentifierPath::parse(path.as_str())
                .ok()
                .map(|path| path.final_name().to_owned()),
        ),
        QuerySource::Join { left, right, .. } => {
            collect_names(left, names);
            collect_names(right, names);
        }
        QuerySource::TableSample { source, .. } => collect_names(source, names),
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

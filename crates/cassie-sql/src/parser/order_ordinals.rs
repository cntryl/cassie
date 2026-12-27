use super::{Expr, OrderExpr, SelectItem, SqlError};
use crate::ast::OrderPosition;

/// Rewrites each `ORDER BY <integer>` item to the output column at that
/// 1-based position of `projection`, as PostgreSQL does. Any other ORDER BY
/// expression is left unchanged. A position that the binder has to resolve, one
/// at or after a `*`, one whose column another item's alias hides, or one that
/// names an untyped constant or an unaliased window function, is kept as a
/// position. The binder must distinguish
/// a compared literal from an identical literal elsewhere in the list.
///
/// # Errors
///
/// Returns an error when a position is outside the select list.
pub(super) fn resolve_order_ordinals(
    order: Vec<OrderExpr>,
    projection: &[SelectItem],
    wildcard_columns: &[String],
) -> Result<Vec<OrderExpr>, SqlError> {
    order
        .into_iter()
        .map(|item| {
            let Expr::IntegerLiteral(position) = item.expr else {
                if let Expr::Column(name) = &item.expr {
                    let reference =
                        crate::column_identifier::ColumnIdentifierPath::parse(name).ok();
                    if reference
                        .as_ref()
                        .is_some_and(crate::column_identifier::ColumnIdentifierPath::is_qualified)
                    {
                        return Ok(item);
                    }
                    let matching = projection.iter().filter(|output| {
                        reference.as_ref().map_or_else(
                            || output.output_name().eq_ignore_ascii_case(name),
                            |reference| reference.matches_field_name(&output.output_name()),
                        )
                    });
                    let mut matching = matching;
                    let Some(first) = matching.next() else {
                        return Ok(item);
                    };
                    let repeated = matching.clone().next().is_some();
                    if matching.any(|output| !same_output_expression(first, output)) {
                        return Err(SqlError::diagnostic(
                            "42702",
                            format!("ORDER BY \"{name}\" is ambiguous"),
                        ));
                    }
                    // A repeated expression and an implicit function label
                    // both read the expression itself, as an ordinal does.
                    let expr = match first {
                        SelectItem::Function { function, alias } if repeated || alias.is_none() => {
                            Expr::Function(Box::new(function.clone()))
                        }
                        SelectItem::Expr { expr, alias: None } => expr.clone(),
                        _ => return Ok(item),
                    };
                    return Ok(OrderExpr { expr, ..item });
                }
                return written_expression(item);
            };
            if wildcard_columns.is_empty()
                && (reaches_wildcard(position, projection)
                    || names_unaliased_window(position, projection))
            {
                return Ok(positional(item, position));
            }
            let expr = output_column_at(position, projection, wildcard_columns)?;
            if matches!(expr, Expr::StringLiteral(_) | Expr::Null)
                || !ordinal_survives_alias_capture(position, &expr, projection)
            {
                return Ok(positional(item, position));
            }
            Ok(OrderExpr { expr, ..item })
        })
        .collect()
}

/// The compound sorter sees the output tuple after both operands have run.
/// Keep validated positions instead of substituting a first-operand expression.
///
/// # Errors
///
/// Returns an error when a position is outside the select list.
pub(super) fn resolve_set_order_ordinals(
    order: Vec<OrderExpr>,
    projection: &[SelectItem],
) -> Result<Vec<OrderExpr>, SqlError> {
    order
        .into_iter()
        .map(|item| {
            let Expr::IntegerLiteral(position) = item.expr else {
                return written_expression(item);
            };
            if !reaches_wildcard(position, projection)
                && !names_unaliased_window(position, projection)
            {
                output_column_at(position, projection, &[])?;
            }
            Ok(positional(item, position))
        })
        .collect()
}

/// `item`, which is not an integer. A string constant orders nothing.
fn written_expression(item: OrderExpr) -> Result<OrderExpr, SqlError> {
    if matches!(item.expr, Expr::StringLiteral(_)) {
        return Err(SqlError::diagnostic(
            "42601",
            "non-integer constant in ORDER BY".to_owned(),
        ));
    }
    Ok(item)
}

/// Whether the item at the 1-based `position` is a window function without an
/// alias, which no expression stands for.
fn names_unaliased_window(position: i64, projection: &[SelectItem]) -> bool {
    usize::try_from(position)
        .ok()
        .and_then(|position| position.checked_sub(1))
        .and_then(|index| projection.get(index))
        .is_some_and(|item| matches!(item, SelectItem::WindowFunction { alias: None, .. }))
}

/// `item` as the place in the output that it was written as.
fn positional(item: OrderExpr, position: i64) -> OrderExpr {
    OrderExpr {
        position: Some(OrderPosition::Written(position)),
        ..item
    }
}

/// ORDER BY column references resolve to the first select-list alias with
/// that name, so a rewritten position must not be captured by a different
/// item's alias (for example `SELECT g, v AS g ... ORDER BY 1`).
fn ordinal_survives_alias_capture(position: i64, expr: &Expr, projection: &[SelectItem]) -> bool {
    let Expr::Column(name) = expr else {
        return true;
    };
    let captures = projection
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            alias_of(item).is_some_and(|alias| {
                crate::column_identifier::ColumnIdentifierPath::stored_field_key(alias)
                    == crate::column_identifier::ColumnIdentifierPath::reference_field_key(name)
            })
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let target = usize::try_from(position - 1).ok();
    captures.is_empty() || captures.len() == 1 && Some(captures[0]) == target
}

fn same_output_expression(left: &SelectItem, right: &SelectItem) -> bool {
    match (left, right) {
        (SelectItem::Column { name: left, .. }, SelectItem::Column { name: right, .. }) => {
            crate::column_identifier::ColumnIdentifierPath::reference_field_key(left)
                == crate::column_identifier::ColumnIdentifierPath::reference_field_key(right)
        }
        (SelectItem::Expr { expr: left, .. }, SelectItem::Expr { expr: right, .. }) => {
            left.structurally_eq(right)
        }
        (
            SelectItem::Function { function: left, .. },
            SelectItem::Function {
                function: right, ..
            },
        ) => left.structurally_eq(right),
        (
            SelectItem::WindowFunction { function: left, .. },
            SelectItem::WindowFunction {
                function: right, ..
            },
        ) => left.structurally_eq(right),
        _ => false,
    }
}

pub(super) fn alias_of(item: &SelectItem) -> Option<&str> {
    match item {
        SelectItem::Wildcard => None,
        SelectItem::Column { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::Expr { alias, .. }
        | SelectItem::WindowFunction { alias, .. } => alias.as_deref(),
    }
}

/// Whether a `*` stands at or before the 1-based `position` of `projection`,
/// so that only the columns it stands for tell what stands there.
fn reaches_wildcard(position: i64, projection: &[SelectItem]) -> bool {
    usize::try_from(position)
        .ok()
        .filter(|position| *position > 0)
        .is_some_and(|position| projection.iter().take(position).any(is_wildcard))
}

fn output_column_at(
    position: i64,
    projection: &[SelectItem],
    wildcard_columns: &[String],
) -> Result<Expr, SqlError> {
    let not_in_list = || {
        SqlError::diagnostic(
            "42P10",
            format!("ORDER BY position {position} is not in select list"),
        )
    };
    let index = usize::try_from(position)
        .ok()
        .and_then(|position| position.checked_sub(1))
        .ok_or_else(not_in_list)?;
    if !wildcard_columns.is_empty() {
        let mut remaining = index;
        for item in projection {
            if is_wildcard(item) {
                if remaining < wildcard_columns.len() {
                    return Ok(Expr::Column(
                        crate::column_identifier::ColumnIdentifierPath::stored_field_key(
                            &wildcard_columns[remaining],
                        ),
                    ));
                }
                remaining -= wildcard_columns.len();
                continue;
            }
            if remaining == 0 {
                return output_column(item);
            }
            remaining -= 1;
        }
        return Err(not_in_list());
    }
    output_column(projection.get(index).ok_or_else(not_in_list)?)
}

fn output_column(item: &SelectItem) -> Result<Expr, SqlError> {
    match item {
        SelectItem::Wildcard => Err(wildcard_error()),
        SelectItem::Column { name, .. }
            if crate::column_identifier::ColumnIdentifierPath::is_qualified_wildcard(name) =>
        {
            Err(wildcard_error())
        }
        SelectItem::Column { name, alias } => Ok(Expr::Column(alias.as_deref().map_or_else(
            || name.clone(),
            crate::column_identifier::ColumnIdentifierPath::stored_field_key,
        ))),
        SelectItem::Function {
            alias: Some(alias), ..
        }
        | SelectItem::Expr {
            alias: Some(alias), ..
        }
        | SelectItem::WindowFunction {
            alias: Some(alias), ..
        } => Ok(Expr::Column(
            crate::column_identifier::ColumnIdentifierPath::stored_field_key(alias),
        )),
        SelectItem::Function {
            function,
            alias: None,
        } => Ok(Expr::Function(Box::new(function.clone()))),
        SelectItem::Expr { expr, alias: None } => Ok(expr.clone()),
        SelectItem::WindowFunction { alias: None, .. } => Err(SqlError::unsupported(
            "ORDER BY position of an unaliased window function is not supported".into(),
        )),
    }
}

fn wildcard_error() -> SqlError {
    SqlError::unsupported("ORDER BY position is not supported with SELECT *".into())
}

pub(super) fn is_wildcard(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Wildcard)
        || matches!(item, SelectItem::Column { name, .. } if crate::column_identifier::ColumnIdentifierPath::is_qualified_wildcard(name))
}

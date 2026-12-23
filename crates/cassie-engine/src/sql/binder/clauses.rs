//! Every expression that belongs to one `SELECT` level.

use super::{Expr, SelectItem, SelectStatement};
use crate::sql::ast::QuerySource;
use cassie_runtime::CassieError;

/// Calls `visit` with the outermost expressions of `select` itself: its
/// clauses, its window functions and the `ON` conditions of its joins. Queries
/// inside its source are levels of their own.
pub(crate) fn try_visit(
    select: &mut SelectStatement,
    visit: &mut impl FnMut(&mut Expr) -> Result<(), CassieError>,
) -> Result<(), CassieError> {
    try_visit_joins(&mut select.source, visit)?;
    for item in &mut select.projection {
        match item {
            SelectItem::Expr { expr, .. } => visit(expr)?,
            SelectItem::Function { function, .. } => {
                function.expressions_mut().try_for_each(&mut *visit)?;
            }
            SelectItem::WindowFunction { function, .. } => {
                function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                    .try_for_each(&mut *visit)?;
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
    }
    select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
        .try_for_each(visit)
}

fn try_visit_joins(
    source: &mut QuerySource,
    visit: &mut impl FnMut(&mut Expr) -> Result<(), CassieError>,
) -> Result<(), CassieError> {
    if let QuerySource::Join {
        left, right, on, ..
    } = source
    {
        try_visit_joins(left, visit)?;
        try_visit_joins(right, visit)?;
        visit(on)?;
    }
    Ok(())
}

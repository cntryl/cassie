//! Rewrites the column references of an expression and of its subqueries.
//!
//! A target alias that a mutation drops while binding must still name the
//! target inside its correlated subqueries: `UPDATE t AS x SET v =
//! (SELECT ... WHERE s.id = x.id)` reads `t.id` from the target row.
use super::{Expr, ParsedStatement, QuerySource, QueryStatement, SelectItem, SelectStatement};
use crate::sql::ast::CteQuery;
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;

/// The new name, if any, of each column reference that a walk reads.
pub(super) trait Rewrite {
    /// Whether to read the subquery whose `FROM` is `source`. An admitted one
    /// is left again with [`Rewrite::leave`].
    fn enter(&mut self, source: &QuerySource) -> bool;
    fn leave(&mut self) {}
    fn rewrite(&mut self, name: &str) -> Result<Option<String>, CassieError>;
}

/// Renames `from.column` to `to.column`, outside the subqueries that have a
/// relation named `from`.
struct Rename<'a> {
    from: &'a str,
    to: &'a str,
}

impl Rewrite for Rename<'_> {
    fn enter(&mut self, source: &QuerySource) -> bool {
        !shadows(source, self.from)
    }

    fn rewrite(&mut self, name: &str) -> Result<Option<String>, CassieError> {
        Ok(renamed(name, self.from, self.to))
    }
}

/// `UPDATE t AS alias`: the alias names `t` inside the statement's subqueries.
pub(super) fn rename_update_alias(statement: &mut crate::sql::ast::UpdateStatement, alias: &str) {
    let target = crate::catalog::local_name(statement.table.as_ref()).to_ascii_lowercase();
    rename_in_subqueries(
        statement
            .assignments
            .iter_mut()
            .map(|(_, expr)| expr)
            .chain(statement.filter.iter_mut())
            .chain(item_exprs(&mut statement.returning)),
        alias,
        &target,
    );
}

/// `DELETE FROM t AS alias`: the alias names `t` inside the subqueries.
pub(super) fn rename_delete_alias(statement: &mut crate::sql::ast::DeleteStatement, alias: &str) {
    let target = crate::catalog::local_name(statement.table.as_ref()).to_ascii_lowercase();
    rename_in_subqueries(
        statement
            .filter
            .iter_mut()
            .chain(item_exprs(&mut statement.returning)),
        alias,
        &target,
    );
}

/// Renames `from.column` to `to.column` in every subquery of `exprs`.
fn rename_in_subqueries<'a>(exprs: impl IntoIterator<Item = &'a mut Expr>, from: &str, to: &str) {
    let from = ColumnIdentifierPath::parse(from)
        .map_or_else(|_| from.to_ascii_lowercase(), |path| path.declared_name());
    let mut rename = Rename { from: &from, to };
    for expr in exprs {
        // A rename refuses no name.
        let _ = subqueries(expr, &mut rename);
    }
}

/// Every expression of a RETURNING list.
pub(super) fn item_exprs(items: &mut [SelectItem]) -> impl Iterator<Item = &mut Expr> {
    items.iter_mut().flat_map(|item| match item {
        SelectItem::Expr { expr, .. } => vec![expr],
        SelectItem::Function { function, .. } => function.expressions_mut().collect(),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter_mut()
            .chain(function.filter.as_deref_mut())
            .chain(&mut function.partition_by)
            .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
            .collect(),
        SelectItem::Wildcard | SelectItem::Column { .. } => Vec::new(),
    })
}

/// Reads the subqueries of `expr`, but not its own references.
fn subqueries(target: &mut Expr, rewrite: &mut dyn Rewrite) -> Result<(), CassieError> {
    if let Some(query) = target.subquery_statement_mut() {
        statement(query, rewrite)?;
    }
    target.try_visit_children_mut(|child| subqueries(child, rewrite))
}

pub(super) fn statement(
    statement: &mut ParsedStatement,
    rewrite: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    match &mut statement.statement {
        QueryStatement::Select(query) => select(query, rewrite),
        _ => Ok(()),
    }
}

fn select(select: &mut SelectStatement, rewrite: &mut dyn Rewrite) -> Result<(), CassieError> {
    if !rewrite.enter(&select.source) {
        return Ok(());
    }
    let read = clauses(select, rewrite);
    rewrite.leave();
    read?;
    match &mut select.set {
        Some(set) => self::select(&mut set.right, rewrite),
        None => Ok(()),
    }
}

fn clauses(select: &mut SelectStatement, rewrite: &mut dyn Rewrite) -> Result<(), CassieError> {
    for cte in &mut select.ctes {
        match &mut cte.query {
            CteQuery::Simple(body) => statement(body, rewrite)?,
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                statement(base, rewrite)?;
                statement(recursive, rewrite)?;
            }
        }
    }
    source(&mut select.source, rewrite)?;
    for item in &mut select.projection {
        if let SelectItem::Column { name, alias } = item {
            if let Some(renamed) = rewrite.rewrite(name)? {
                if alias.is_none() && !name.ends_with('*') {
                    *alias = ColumnIdentifierPath::parse(name)
                        .ok()
                        .map(|path| path.implicit_output_label());
                }
                *name = renamed;
            }
        }
    }
    for target in item_exprs(&mut select.projection)
        .chain(select.filter.iter_mut())
        .chain(select.having.iter_mut())
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
        .chain(select.limit.iter_mut())
        .chain(select.offset.iter_mut())
    {
        expr(target, rewrite)?;
    }
    Ok(())
}

pub(super) fn source(
    target: &mut QuerySource,
    rewrite: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    match target {
        QuerySource::Aliased { source: inner, .. } => source(inner, rewrite),
        QuerySource::TableSample {
            source: inner,
            rate,
            repeatable,
            ..
        } => {
            source(inner, rewrite)?;
            expr(rate, rewrite)?;
            repeatable
                .as_mut()
                .map_or(Ok(()), |seed| expr(seed, rewrite))
        }
        QuerySource::Subquery { select: query, .. } => select(query, rewrite),
        QuerySource::Join {
            left, right, on, ..
        } => {
            source(left, rewrite)?;
            source(right, rewrite)?;
            expr(on, rewrite)
        }
        QuerySource::TableFunction { function, .. } => {
            for arg in function.expressions_mut() {
                expr(arg, rewrite)?;
            }
            Ok(())
        }
        QuerySource::Values { rows } => {
            for value in rows.iter_mut().flatten() {
                expr(value, rewrite)?;
            }
            Ok(())
        }
        QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => Ok(()),
    }
}

/// Reads `target` and its subqueries.
pub(super) fn expr(target: &mut Expr, rewrite: &mut dyn Rewrite) -> Result<(), CassieError> {
    if let Expr::Column(name) = target {
        if let Some(renamed) = rewrite.rewrite(name)? {
            *name = renamed;
        }
        return Ok(());
    }
    if let Some(query) = target.subquery_statement_mut() {
        statement(query, rewrite)?;
    }
    target.try_visit_children_mut(|child| expr(child, rewrite))
}

fn renamed(name: &str, from: &str, to: &str) -> Option<String> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    (path.namespace_qualifier()? == from).then(|| format!("{to}.{}", path.field_lookup_key()))
}

fn shadows(source: &QuerySource, name: &str) -> bool {
    match source {
        QuerySource::Aliased { alias, .. } | QuerySource::Subquery { alias, .. } => {
            ColumnIdentifierPath::parse(alias).is_ok_and(|path| path.declared_name() == name)
        }
        QuerySource::Collection(path) => {
            crate::catalog::local_name(path).eq_ignore_ascii_case(name)
        }
        QuerySource::Cte(alias) | QuerySource::TableFunction { name: alias, .. } => {
            alias.eq_ignore_ascii_case(name)
        }
        QuerySource::Join { left, right, .. } => shadows(left, name) || shadows(right, name),
        QuerySource::TableSample { source, .. } => shadows(source, name),
        QuerySource::Values { .. } | QuerySource::SingleRow => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_rename_target_alias_in_window_filter() {
        // Arrange
        let parsed =
            crate::sql::parse_statement("SELECT SUM(1) FILTER (WHERE target.id = 1) OVER ()")
                .expect("window aggregate query");
        let QueryStatement::Select(mut query) = parsed.statement else {
            panic!("SELECT statement");
        };

        // Act
        let mut rename = Rename {
            from: "target",
            to: "records",
        };
        select(&mut query, &mut rename).expect("rename");

        // Assert
        let SelectItem::WindowFunction { function, .. } = &query.projection[0] else {
            panic!("window projection");
        };
        let filter = function.filter.as_deref().expect("window filter");
        assert!(filter.any_descendant_or_self(&mut |expr| {
            matches!(expr, Expr::Column(name) if name == "records.id")
        }));
    }
}

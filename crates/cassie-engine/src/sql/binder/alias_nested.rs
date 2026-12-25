//! Rewrite only qualified outer references across an existing nested scope.

use super::{ColumnIdentifierPath, Expr, Namespace, QuerySource, SelectItem};
use crate::sql::ast::{CteQuery, ParsedStatement, QueryStatement, SelectStatement};
use cassie_runtime::CassieError;

pub(super) fn rewrite(
    statement: &mut ParsedStatement,
    outer: &[Namespace],
) -> Result<(), CassieError> {
    let outer = outer.iter().collect::<Vec<_>>();
    rewrite_inherited(statement, &outer)
}

fn rewrite_inherited(
    statement: &mut ParsedStatement,
    outer: &[&Namespace],
) -> Result<(), CassieError> {
    if let QueryStatement::Select(select) = &mut statement.statement {
        query_inherited(select, outer)?;
    }
    Ok(())
}

fn rewrite_below_source(
    statement: &mut ParsedStatement,
    source: &QuerySource,
    outer: &[&Namespace],
) -> Result<(), CassieError> {
    if !outer.iter().any(|space| shadows(source, &space.name)) {
        return rewrite_inherited(statement, outer);
    }
    let visible = outer
        .iter()
        .copied()
        .filter(|space| !shadows(source, &space.name))
        .collect::<Vec<_>>();
    rewrite_inherited(statement, &visible)
}

fn shadows(source: &QuerySource, name: &str) -> bool {
    match source {
        QuerySource::Aliased { alias, .. } | QuerySource::Subquery { alias, .. } => {
            ColumnIdentifierPath::parse(alias).is_ok_and(|path| path.declared_name() == name)
        }
        // Tables whose names differ only in case are different relations.
        QuerySource::Collection(path) => path.local_component().is_some_and(|table| {
            table.value() == name
                // An unquoted spelling folds to lower case.
                || (!table.is_delimited()
                    && table.value().eq_ignore_ascii_case(name)
                    && !name.bytes().any(|byte| byte.is_ascii_uppercase()))
        }),
        QuerySource::Cte(alias) | QuerySource::TableFunction { name: alias, .. } => {
            alias.eq_ignore_ascii_case(name)
        }
        QuerySource::Join { left, right, .. } => shadows(left, name) || shadows(right, name),
        QuerySource::TableSample { source, .. } => shadows(source, name),
        QuerySource::Values { .. } | QuerySource::SingleRow => false,
    }
}

fn expression(
    expr: &mut Expr,
    source: &QuerySource,
    outer: &[&Namespace],
) -> Result<(), CassieError> {
    if let Expr::Column(name) = expr {
        if crate::sql::projection_slot::ProjectionSlot::parse(name).is_some() {
            return Ok(());
        }
        let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
        if let Some(qualifier) = path.namespace_qualifier() {
            if !shadows(source, &qualifier) {
                if let Some(space) = outer.iter().copied().find(|space| space.name == qualifier) {
                    *name = super::reference(name, std::slice::from_ref(space), false)?;
                }
            }
        }
        return Ok(());
    }
    if let Expr::Exists(statement) = expr {
        return rewrite_below_source(statement, source, outer);
    }
    if let Expr::Subquery(subquery) = expr {
        rewrite_below_source(&mut subquery.query, source, outer)?;
    }
    let mut failure = None;
    *expr = expr.map_children(|child| {
        let mut child = child.clone();
        if let Err(error) = expression(&mut child, source, outer) {
            failure = Some(error);
        }
        child
    });
    failure.map_or(Ok(()), Err)
}

/// Rewrites the outer references of a `GRAPH_TABLE` expression. A pattern variable shadows an
/// outer relation of the same name, so references it owns stay as written.
fn graph_expression(
    expr: &mut Expr,
    source: &QuerySource,
    outer: &[&Namespace],
    owned: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    if let Expr::Column(name) = expr {
        let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
        if path
            .namespace_qualifier()
            .is_some_and(|qualifier| owned.contains(&qualifier))
        {
            return Ok(());
        }
        return expression(expr, source, outer);
    }
    expr.try_visit_children_mut(|child| graph_expression(child, source, outer, owned))
}

pub(super) fn query(select: &mut SelectStatement, outer: &[Namespace]) -> Result<(), CassieError> {
    let outer = outer.iter().collect::<Vec<_>>();
    query_inherited(select, &outer)
}

fn query_inherited(select: &mut SelectStatement, outer: &[&Namespace]) -> Result<(), CassieError> {
    let scope = select.source.clone();
    source(&mut select.source, &scope, outer)?;
    for item in &mut select.projection {
        match item {
            SelectItem::Column { name, .. } => {
                let mut expr = Expr::Column(name.clone());
                expression(&mut expr, &select.source, outer)?;
                if let Expr::Column(next) = expr {
                    *name = next;
                }
            }
            SelectItem::Expr { expr, .. } => expression(expr, &select.source, outer)?,
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    expression(expr, &select.source, outer)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                {
                    expression(expr, &select.source, outer)?;
                }
                for order in &mut function.order_by {
                    expression(&mut order.expr, &select.source, outer)?;
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
        .chain(&mut select.limit)
        .chain(&mut select.offset)
    {
        expression(expr, &select.source, outer)?;
    }
    for order in &mut select.order {
        expression(&mut order.expr, &select.source, outer)?;
    }
    for cte in &mut select.ctes {
        match &mut cte.query {
            CteQuery::Simple(statement) => rewrite_inherited(statement, outer)?,
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                rewrite_inherited(base, outer)?;
                rewrite_inherited(recursive, outer)?;
            }
        }
    }
    if let Some(set) = &mut select.set {
        query_inherited(&mut set.right, outer)?;
    }
    Ok(())
}

fn source(
    source: &mut QuerySource,
    scope: &QuerySource,
    outer: &[&Namespace],
) -> Result<(), CassieError> {
    match source {
        QuerySource::Join {
            left, right, on, ..
        } => {
            expression(on, scope, outer)?;
            self::source(left, scope, outer)?;
            // A lateral right input sees the preceding left relation before
            // a more distant alias of the same name. The right input's own
            // alias is still outside its definition.
            if super::join_using::lateral_source(right)
                && outer.iter().any(|space| shadows(left, &space.name))
            {
                let visible = outer
                    .iter()
                    .copied()
                    .filter(|space| !shadows(left, &space.name))
                    .collect::<Vec<_>>();
                self::source(right, scope, &visible)?;
            } else {
                self::source(right, scope, outer)?;
            }
        }
        // These namespaces belong to a lexical ancestor. The separate
        // same-level source rewrite still requires LATERAL.
        QuerySource::Subquery { select, .. } => query_inherited(select, outer)?,
        QuerySource::TableFunction {
            function,
            lateral: true,
            form,
            ..
        } => {
            for expr in function.expressions_mut() {
                expression(expr, scope, outer)?;
            }
            if let Some(table) = form.as_deref_mut().and_then(|form| form.graph_table_mut()) {
                let owned = table
                    .variable_names()
                    .map(str::to_owned)
                    .collect::<std::collections::HashSet<_>>();
                for expr in table.expressions_mut() {
                    graph_expression(expr, scope, outer, &owned)?;
                }
            }
        }
        QuerySource::Aliased { source, .. } => self::source(source, scope, outer)?,
        _ => {}
    }
    Ok(())
}

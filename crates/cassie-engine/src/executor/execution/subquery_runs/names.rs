//! Which names in a subquery stand for columns of the rows around it.
//!
//! The binder checks the names of a query and of the queries in its source, but
//! not those of the subqueries in its expressions, which it binds when they
//! run. A name in one of them belongs to the closest query that has it.

use super::super::{ExistsResolutionContext, Expr, SelectItem};
use super::closed_plan;
use crate::sql::ast::{CteQuery, ParsedStatement, QuerySource, QueryStatement, SelectStatement};
use crate::sql::binder::clauses;

/// The names of a subquery that its own source does not have, those in nested
/// subqueries included. `None` when they cannot all be told apart.
pub(super) fn of_outer_rows(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
) -> Option<Vec<String>> {
    let mut nested_own = Vec::new();
    let names = split(context, select, &mut nested_own)?.outer;
    // The same name for a column of the row and for one of a nested query.
    (!names.iter().any(|name| nested_own.contains(name))).then_some(names)
}

struct Names {
    own: Vec<String>,
    outer: Vec<String>,
}

fn split(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
    nested_own: &mut Vec<String>,
) -> Option<Names> {
    if has_unseen_names(select) {
        return None;
    }
    let mut names = Vec::new();
    for item in &select.projection {
        if let SelectItem::Column { name, .. } = item {
            add(name, &mut names);
        }
    }
    let mut statements = Vec::new();
    let mut read = |expression: &Expr| {
        expression.any_descendant_or_self(&mut |node| {
            if let Expr::Column(name) = node {
                add(name, &mut names);
            } else if let Some(statement) = node.subquery_statement() {
                statements.push(statement.clone());
            }
            false
        })
    };
    any_expression(select, &mut read);
    for argument in sample_arguments(&select.source) {
        read(argument);
    }
    for statement in statements {
        let QueryStatement::Select(nested) = &statement.statement else {
            return None;
        };
        if nested.set.is_some() {
            return None;
        }
        let nested = split(context, nested, nested_own)?;
        nested.outer.iter().for_each(|name| add(name, &mut names));
        nested_own.extend(nested.own);
    }
    let mut probe = only_source(select);
    probe.projection = vec![SelectItem::Expr {
        expr: Expr::IntegerLiteral(1),
        alias: None,
    }];
    closed_plan(context, &parsed(probe.clone()))?;
    let (own, outer): (Vec<_>, Vec<_>) = names.into_iter().partition(|name| {
        probe.projection = vec![SelectItem::Column {
            name: name.clone(),
            alias: None,
        }];
        closed_plan(context, &parsed(probe.clone())).is_some()
    });
    // `ORDER BY` can also mean a column of the output by such a name.
    let labels = select.projection.iter().filter_map(|item| match item {
        SelectItem::Expr { alias, .. }
        | SelectItem::Column { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::WindowFunction { alias, .. } => alias.as_deref(),
        SelectItem::Wildcard => None,
    });
    for label in labels {
        if outer.iter().any(|name| name.eq_ignore_ascii_case(label)) {
            return None;
        }
    }
    Some(Names { own, outer })
}

/// Adds a column name. The `*` of `COUNT(*)` is none.
pub(super) fn add(name: &str, names: &mut Vec<String>) {
    if name != "*" && !names.iter().any(|known| known == name) {
        names.push(name.to_owned());
    }
}

/// Whether `test` holds for one of the outermost expressions of `select`.
pub(super) fn any_expression(
    select: &SelectStatement,
    test: &mut impl FnMut(&Expr) -> bool,
) -> bool {
    let mut found = false;
    let visited = clauses::try_visit(&mut select.clone(), &mut |expression| {
        found |= test(expression);
        Ok(())
    });
    debug_assert!(visited.is_ok(), "a visit that only looks cannot fail");
    found
}

/// Whether a query contains a subquery anywhere.
pub(super) fn has_subquery(select: &SelectStatement) -> bool {
    any_expression(select, &mut |expression| expression.contains_subquery())
        || bounds(select).any(Expr::contains_subquery)
        || samples_by_subquery(&select.source)
        || has_unseen_subquery(select)
}

/// Whether a clause that `split` does not look at can mention an outer row.
fn has_unseen_names(select: &SelectStatement) -> bool {
    has_unseen_subquery(select)
        || bounds(select).any(|bound| {
            bound.any_descendant_or_self(&mut |node| {
                matches!(node, Expr::Column(_)) || node.subquery_statement().is_some()
            })
        })
}

fn bounds(select: &SelectStatement) -> impl Iterator<Item = &Expr> {
    select.limit.iter().chain(&select.offset)
}

/// Whether there is a subquery in the source, a `WITH` query or a set operand.
fn has_unseen_subquery(select: &SelectStatement) -> bool {
    joined_have_subquery(&select.source)
        || select.ctes.iter().any(|cte| match &cte.query {
            CteQuery::Simple(statement) => statement_has_subquery(statement),
            CteQuery::Recursive {
                base, recursive, ..
            } => statement_has_subquery(base) || statement_has_subquery(recursive),
        })
        || select
            .set
            .as_ref()
            .is_some_and(|set| has_subquery(&set.right))
}

fn statement_has_subquery(statement: &ParsedStatement) -> bool {
    match &statement.statement {
        QueryStatement::Select(select) => has_subquery(select),
        _ => true,
    }
}

/// The conditions of these joins are clauses of the query itself.
fn joined_have_subquery(source: &QuerySource) -> bool {
    match source {
        QuerySource::Join { left, right, .. } => {
            joined_have_subquery(left) || joined_have_subquery(right)
        }
        _ => source_has_subquery(source),
    }
}

fn source_has_subquery(source: &QuerySource) -> bool {
    match source {
        QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => false,
        // `split` reads the sample arguments with the clauses of the query.
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_has_subquery(source)
        }
        QuerySource::Values { rows } => rows.iter().flatten().any(Expr::contains_subquery),
        QuerySource::TableFunction { function, form, .. } => {
            form.is_some() || function.expressions().any(Expr::contains_subquery)
        }
        QuerySource::Subquery { select, .. } => has_subquery(select),
        QuerySource::Join {
            left, right, on, ..
        } => source_has_subquery(left) || source_has_subquery(right) || on.contains_subquery(),
    }
}

/// Whether a sample argument of `source` has a subquery, in which no value can
/// stand for a column of the row.
pub(super) fn samples_by_subquery(source: &QuerySource) -> bool {
    sample_arguments(source)
        .into_iter()
        .any(Expr::contains_subquery)
}

/// The arguments of each `TABLESAMPLE` in a `FROM` clause. A derived table
/// keeps its own.
fn sample_arguments(source: &QuerySource) -> Vec<&Expr> {
    match source {
        QuerySource::Aliased { source, .. } => sample_arguments(source),
        QuerySource::Join { left, right, .. } => {
            let mut arguments = sample_arguments(left);
            arguments.extend(sample_arguments(right));
            arguments
        }
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            let mut arguments = sample_arguments(source);
            arguments.push(rate);
            arguments.extend(repeatable);
            arguments
        }
        _ => Vec::new(),
    }
}

pub(super) fn parsed(select: SelectStatement) -> ParsedStatement {
    ParsedStatement {
        raw_sql: String::new(),
        statement: QueryStatement::Select(Box::new(select)),
    }
}

/// `select` without any clause but its source.
fn only_source(select: &SelectStatement) -> SelectStatement {
    SelectStatement {
        source: select.source.clone(),
        ctes: select.ctes.clone(),
        recursive: select.recursive,
        distinct: false,
        distinct_on: Vec::new(),
        projection: Vec::new(),
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    }
}

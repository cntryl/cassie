//! Which names in a subquery stand for columns of the rows around it.
//!
//! The binder checks the names of a query and of the queries in its source, but
//! not those of the subqueries in its expressions, which it binds when they
//! run. A name in one of them belongs to the closest query that has it, and a
//! qualified one to the closest query that has the relation, whether or not
//! this relation has the column.

use std::collections::HashSet;

use super::super::{ExistsResolutionContext, Expr, QueryError, SelectItem};
use super::{closed_plan, plan_alone};
use crate::sql::ast::{CteQuery, ParsedStatement, QuerySource, QueryStatement, SelectStatement};
use crate::sql::binder::clauses;
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::{CassieError, DiagnosticError};

/// The names of a subquery that its own source does not have, those in nested
/// subqueries included. `None` when they cannot all be told apart. Refuses a
/// name that no row around the subquery can answer for either.
pub(super) fn of_outer_rows(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
) -> Result<Option<Vec<String>>, QueryError> {
    let found = outer_names(context, select, Unclear::Stop)?;
    Ok(found.clear.then_some(found.names))
}

/// As [`of_outer_rows`], but with the names that can be told when others cannot.
pub(super) fn seen_of_outer_rows(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
) -> Result<OuterNames, QueryError> {
    outer_names(context, select, Unclear::GoOn)
}

/// The names that a subquery takes from the rows around it.
#[derive(Default)]
pub(in crate::executor::execution) struct OuterNames {
    pub(in crate::executor::execution) names: Vec<String>,
    /// Whether these are all, and none is also the name of a column of a
    /// nested query.
    pub(in crate::executor::execution) clear: bool,
}

fn outer_names(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
    unclear: Unclear,
) -> Result<OuterNames, QueryError> {
    let mut nested_own = Vec::new();
    let found = split(context, select, &mut nested_own, unclear)?;
    // The same name for a column of the row and for one of a nested query.
    let clear = found.clear && !found.outer.iter().any(|name| nested_own.contains(name));
    Ok(OuterNames {
        names: found.outer,
        clear,
    })
}

/// What to do about a query some of whose names cannot be told.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unclear {
    Stop,
    GoOn,
}

#[derive(Default)]
struct Names {
    own: Vec<String>,
    outer: Vec<String>,
    /// Whether these are all names of the query.
    clear: bool,
}

fn split(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
    nested_own: &mut Vec<String>,
    unclear: Unclear,
) -> Result<Names, QueryError> {
    let mut clear = !has_unseen_names(select);
    if !clear && unclear == Unclear::Stop {
        return Ok(Names::default());
    }
    let (mut names, statements) = mentioned(select);
    for mut statement in statements {
        let nested = match &mut statement.statement {
            QueryStatement::Select(nested) if nested.set.is_none() => {
                cassie_sql::with_reads::inherit_definitions(nested, &select.ctes);
                split(context, nested, nested_own, unclear)?
            }
            _ => Names::default(),
        };
        if !nested.clear && unclear == Unclear::Stop {
            return Ok(Names::default());
        }
        clear &= nested.clear;
        nested.outer.iter().for_each(|name| add(name, &mut names));
        nested_own.extend(nested.own);
    }
    let mut probe = only_source(select);
    probe.projection = vec![SelectItem::Expr {
        expr: Expr::IntegerLiteral(1),
        alias: None,
    }];
    if closed_plan(context, &parsed(probe.clone())).is_none() {
        return Ok(Names::default());
    }
    // The conditions bind, and they give the query no names.
    super::join_terms::without_conditions(&mut probe.source);
    let (mut own, mut outer) = (Vec::new(), Vec::new());
    for name in names {
        probe.projection = vec![SelectItem::Column {
            name: name.clone(),
            alias: None,
        }];
        let Err(error) = plan_alone(context, &parsed(probe.clone())) else {
            own.push(name);
            continue;
        };
        if labels(select).any(|label| name.eq_ignore_ascii_case(label)) {
            // `ORDER BY` can also mean a column of the output by such a name.
            clear = false;
        } else if let Some(refusal) = refusal(&select.source, &name, &error) {
            return Err(refusal);
        } else {
            outer.push(name);
        }
    }
    Ok(Names { own, outer, clear })
}

/// The column names that the clauses of `select` itself mention, and the
/// subqueries in them.
fn mentioned(select: &SelectStatement) -> (Vec<String>, Vec<ParsedStatement>) {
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
    // A bare ORDER BY label reads the projection, including the label a
    // positional key was lowered to. It cannot be a separate outer column.
    let mut scoped = select.clone();
    scoped.order.retain(|order| {
        let Expr::Column(name) = &order.expr else {
            return true;
        };
        !ColumnIdentifierPath::parse(name).is_ok_and(|path| {
            !path.is_qualified() && labels(select).any(|label| path.matches_field_name(label))
        })
    });
    let visited = clauses::try_visit(&mut scoped, &mut |expression| {
        read(expression);
        Ok(())
    });
    debug_assert!(visited.is_ok(), "a visit that only looks cannot fail");
    for argument in sample_arguments(&select.source) {
        read(argument);
    }
    (names, statements)
}

/// The names that `select` gives its output columns.
fn labels(select: &SelectStatement) -> impl Iterator<Item = &str> {
    select.projection.iter().filter_map(|item| match item {
        SelectItem::Expr { alias, .. }
        | SelectItem::Column { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::WindowFunction { alias, .. } => alias.as_deref(),
        SelectItem::Wildcard => None,
    })
}

/// Why a name that a query with this `source` does not bind is no column of
/// the rows around it either: the query has more than one such column, or it
/// has the relation that the name is qualified by.
fn refusal(source: &QuerySource, name: &str, error: &QueryError) -> Option<QueryError> {
    match error {
        QueryError::Cassie(CassieError::AmbiguousColumn(_)) => {
            Some(CassieError::AmbiguousColumn(name.to_owned()).into())
        }
        QueryError::Cassie(CassieError::UndefinedColumn(_)) if is_column_of(source, name) => {
            // Callers take an `UndefinedColumn` for one of the row around.
            let message = CassieError::UndefinedColumn(name.to_owned()).to_string();
            Some(CassieError::from(DiagnosticError::new("42703", message)).into())
        }
        _ => None,
    }
}

/// Whether `name` is qualified by a relation of `source`.
pub(super) fn is_column_of(source: &QuerySource, name: &str) -> bool {
    let Ok(column) = ColumnIdentifierPath::parse(name) else {
        return false;
    };
    let mut relations = HashSet::new();
    source_qualifiers(source, &mut relations);
    column.is_qualified()
        && column.final_name() != "*"
        && spells(&relations, &written_qualifier(&column))
}

/// The names that the relations of `source` are known by, as they are spelled.
pub(in crate::executor::execution) fn source_qualifiers(
    source: &QuerySource,
    out: &mut HashSet<String>,
) {
    match source {
        QuerySource::Collection(name) => {
            out.insert(crate::catalog::local_name(name));
            out.insert(name.to_string());
        }
        QuerySource::Cte(name) => {
            out.insert(crate::catalog::canonical_identifier_component(name));
        }
        QuerySource::TableFunction { name, .. } => {
            out.insert(name.clone());
        }
        QuerySource::Aliased { alias, .. } | QuerySource::Subquery { alias, .. } => {
            out.insert(alias.clone());
        }
        QuerySource::TableSample { source, .. } => source_qualifiers(source, out),
        QuerySource::Join { left, right, .. } => {
            source_qualifiers(left, out);
            source_qualifiers(right, out);
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

/// The qualifier of `column` as it is spelled.
pub(in crate::executor::execution) fn written_qualifier(column: &ColumnIdentifierPath) -> String {
    let key = column.namespace_key();
    key.strip_suffix(&format!(".{}", column.field_lookup_key()))
        .unwrap_or_default()
        .to_string()
}

/// Whether `qualifiers` has `qualifier` as it is spelled, quoted or not.
pub(in crate::executor::execution) fn spells(
    qualifiers: &HashSet<String>,
    qualifier: &str,
) -> bool {
    let bare = qualifier.trim_matches('"');
    qualifiers.iter().any(|name| name.trim_matches('"') == bare)
}

/// Adds a column name. The `*` of `COUNT(*)` is none.
pub(super) fn add(name: &str, names: &mut Vec<String>) {
    if name != "*" && !names.iter().any(|known| known == name) {
        names.push(name.to_owned());
    }
}

/// Whether `test` holds for one of the outermost expressions of `select`.
pub(in crate::executor::execution) fn any_expression(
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
pub(in crate::executor::execution) fn has_subquery(select: &SelectStatement) -> bool {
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

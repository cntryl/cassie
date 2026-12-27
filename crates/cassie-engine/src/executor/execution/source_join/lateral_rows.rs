//! Runs the subquery on the right of a lateral join once for all left rows,
//! where the correlated subqueries of an expression would be run once too.

use super::super::super::subquery_runs::{self, has_subquery, Need, Subqueries};
use super::super::super::ExistsResolutionContext;
use super::{
    execute_query_source_in_scope, prepare_join_rows, ExplainPhase, JoinExecutionSpec,
    SourceRowScope,
};
use super::{BatchRow, CteContext, Expr, QueryError, QuerySource, SourceExecutionEnv, Value};
use crate::sql::ast::{ParsedStatement, QueryStatement, SelectItem, SelectStatement};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, value_clone_bytes};
use std::collections::HashSet;

/// The subquery of `source` as a statement, when it is a lateral one. A
/// subquery inside of it can mean a row further out, which only a run for each
/// row can tell. So can a column that the binder already wrote in the form that
/// a row has it: a second binding would take it for one of the row around.
pub(super) fn statement(source: &QuerySource) -> Option<ParsedStatement> {
    match source {
        QuerySource::Subquery {
            select,
            lateral: true,
            ..
        } if !has_subquery(select) && !has_bound_names(select) => Some(ParsedStatement {
            raw_sql: String::new(),
            statement: QueryStatement::Select(select.clone()),
        }),
        _ => None,
    }
}

/// Whether `select` names a column of its own source in the form of a row.
fn has_bound_names(select: &SelectStatement) -> bool {
    let mut relations = HashSet::new();
    subquery_runs::source_qualifiers(&select.source, &mut relations);
    let carriers: Vec<_> = relations
        .iter()
        .map(|relation| format!("{}.", cassie_binder::aliases::qualifier(relation)))
        .collect();
    let is_bound = |name: &str| carriers.iter().any(|carrier| name.starts_with(carrier));
    let mentions = |expr: &Expr| {
        expr.any_descendant_or_self(
            &mut |node| matches!(node, Expr::Column(name) if is_bound(name)),
        )
    };
    let returned =
        |item: &SelectItem| matches!(item, SelectItem::Column { name, .. } if is_bound(name));
    select.projection.iter().any(returned)
        || subquery_runs::any_expression(select, &mut |expr| mentions(expr))
}

/// Whether `statement` returns a column of `outer` whose type its value does
/// not tell. The value alone would lose it.
fn returns_untold_type(statement: &ParsedStatement, outer: &BatchRow) -> bool {
    let QueryStatement::Select(select) = &statement.statement else {
        return true;
    };
    let is_untold = |name: &str| {
        std::iter::successors(Some(outer), |row| row.outer_scope().map(AsRef::as_ref))
            .find_map(|row| Some((row, row.get(name)?)))
            .is_some_and(|(row, value)| {
                let mut typed = row.entries().iter().zip(row.data_types());
                typed.any(|((_, held), data_type)| {
                    std::ptr::eq(held, value) && data_type.travels_with_rows()
                })
            })
    };
    let mentions = |expr: &Expr| {
        expr.any_descendant_or_self(
            &mut |node| matches!(node, Expr::Column(name) if is_untold(name)),
        )
    };
    select.projection.iter().any(|item| match item {
        SelectItem::Column { name, .. } => is_untold(name),
        SelectItem::Expr { expr, .. } => mentions(expr),
        SelectItem::Function { function, .. } => function.expressions().any(mentions),
        SelectItem::WindowFunction { function, .. } => {
            crate::sql::functions::window_inputs(function).any(mentions)
        }
        SelectItem::Wildcard => false,
    })
}

/// The rows of [`known_rows`]. A result for all rows can need more memory than
/// the one for each row, so when it does not fit, no other row asks for it.
pub(super) fn rows(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    once: &mut Option<(&Subqueries<'_>, &ParsedStatement)>,
    outer: &BatchRow,
    template: &BatchRow,
) -> Result<Option<(Vec<BatchRow>, QueryMemoryReservation)>, QueryError> {
    match known_rows(env, ctes, *once, outer, template) {
        Err(QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(_))) => {
            *once = None;
            Ok(None)
        }
        rows => rows,
    }
}

/// The right rows for the left row `outer`, shaped as `template`, or `None`
/// when the source has to run for that row.
fn known_rows(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    once: Option<(&Subqueries<'_>, &ParsedStatement)>,
    outer: &BatchRow,
    template: &BatchRow,
) -> Result<Option<(Vec<BatchRow>, QueryMemoryReservation)>, QueryError> {
    let Some((subqueries, statement)) =
        once.filter(|(_, statement)| !returns_untold_type(statement, outer))
    else {
        return Ok(None);
    };
    let context = ExistsResolutionContext {
        cassie: env.cassie,
        session: env.session,
        binding_context: env.binding_context,
        cte_context: ctes,
        user_functions: env.user_functions,
        params: env.params,
        parameter_type_oids: env.parameter_type_oids,
        controls: env.controls,
        outer_row: Some(outer),
        subqueries: Some(subqueries),
    };
    let width = template.entries().len();
    let Some(found) = subquery_runs::rows(&context, statement, Need::Columns(width))? else {
        return Ok(None);
    };
    let mut bytes = 0;
    for row in &found.rows {
        if row.len() != width {
            return Ok(None);
        }
        bytes = add(bytes, std::mem::size_of::<BatchRow>())?;
        for (entry, value) in template.entries().iter().zip(row) {
            let held = add(std::mem::size_of_val(entry), value_clone_bytes(value)?)?;
            bytes = add(bytes, held)?;
        }
    }
    let memory = env.controls.reserve_query_memory(bytes)?;
    let shaped = |values: &Vec<Value>| {
        let mut row = template.clone();
        for ((_, held), value) in row.entries_mut().iter_mut().zip(values) {
            held.clone_from(value);
        }
        row
    };
    Ok(Some((found.rows.iter().map(shaped).collect(), memory)))
}

/// Runs the right side of the join for the left row in `scope`.
pub(super) fn rows_of_one(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    ctes: &mut CteContext,
    scope: SourceRowScope<'_>,
    budget: Option<usize>,
) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
    let (batches, _text_fields) =
        execute_query_source_in_scope(env, spec.right, ctes, true, scope, budget, spec.traversal)?;
    prepare_join_rows(env, batches, ExplainPhase::JoinPrepareRight)
}

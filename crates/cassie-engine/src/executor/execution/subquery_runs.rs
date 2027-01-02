//! Runs the subqueries of an expression as few times as their answer allows.
//!
//! A subquery that mentions the row around it has another answer for every row,
//! but it seldom has to be planned and run for each of them:
//!
//! * One that mentions nothing of the row runs once.
//! * One that compares its own columns with values of the row for equality
//!   (`o.cid = c.id`) runs once for all rows, with those columns added to its
//!   output, and its rows are then looked up by them.
//! * Any other one is planned once, with the values of the row as parameters.
//!   When an index leads with a compared column, the second kind starts this
//!   way too, because few rows are cheaper to look up than a table is to read.
//!
//! What fits none of these is planned and run for every row by the callers.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use super::dispatch::build_exists_logical_plan;
use super::{
    execute_plan_with_outer_row, plan_execution_env_with_binding_context,
    plan_execution_env_with_parameter_oids, subquery_eval::is_interruption, BatchRow,
    ExistsResolutionContext, Expr, LogicalPlan, QueryError, QuerySource, SelectItem, Value,
};
use crate::sql::ast::{ParsedStatement, QueryStatement, SubqueryRows};
use crate::sql::ColumnIdentifierPath;
use by_key::ByKey;
pub(super) use by_key::{of_known_kinds, semantic_key, Kind};
pub(super) use keys::ByHash;
pub(super) use names::{
    any_expression, has_subquery, source_qualifiers, spells, written_qualifier, OuterNames,
};
use shape::{Outer, Shape};

mod by_key;
mod join_terms;
mod keys;
mod names;
mod shape;

/// The subqueries of the expressions that one phase evaluates for the rows of
/// `source`.
///
/// It borrows the expressions, and the address of a statement tells which one
/// it is. A phase has to evaluate these expressions and not copies of them.
pub(super) struct Subqueries<'e> {
    source: &'e QuerySource,
    nodes: Vec<Node<'e>>,
}

struct Node<'e> {
    statement: &'e ParsedStatement,
    state: RefCell<State>,
}

enum State {
    New,
    EveryRow,
    Known(Arc<SubqueryRows>),
    Planned(Box<Planned>),
}

struct Planned {
    outer: Outer,
    lookup: LogicalPlan,
    /// How often to look up rows before all of them are read.
    lookups: u64,
    keyed: Option<shape::Keyed>,
    rows: Option<ByKey>,
}

impl<'e> Subqueries<'e> {
    pub(super) fn of(
        source: &'e QuerySource,
        expressions: impl IntoIterator<Item = &'e Expr>,
    ) -> Self {
        let mut nodes = Vec::new();
        for expression in expressions {
            collect(expression, &mut nodes);
        }
        Self { source, nodes }
    }

    pub(super) fn of_items(source: &'e QuerySource, items: &'e [SelectItem]) -> Self {
        Self::of(source, []).and_items(items)
    }

    /// Also covers the subqueries of a select list.
    pub(super) fn and_items(mut self, items: &'e [SelectItem]) -> Self {
        for item in items {
            match item {
                SelectItem::Expr { expr, .. } => collect(expr, &mut self.nodes),
                SelectItem::Function { function, .. } => function
                    .expressions()
                    .for_each(|argument| collect(argument, &mut self.nodes)),
                SelectItem::WindowFunction { function, .. } => {
                    crate::sql::functions::window_inputs(function)
                        .for_each(|input| collect(input, &mut self.nodes));
                }
                SelectItem::Column { .. } | SelectItem::Wildcard => {}
            }
        }
        self
    }

    /// The subqueries of a write, whose rows carry the names around them.
    pub(super) fn of_write(expressions: impl IntoIterator<Item = &'e Expr>) -> Self {
        Self::of(&QuerySource::SingleRow, expressions)
    }

    /// Also covers whole statements.
    pub(super) fn and_statements(
        mut self,
        statements: impl IntoIterator<Item = &'e ParsedStatement>,
    ) -> Self {
        self.nodes
            .extend(statements.into_iter().map(|statement| Node {
                statement,
                state: RefCell::new(State::New),
            }));
        self
    }

    pub(super) fn source(&self) -> &'e QuerySource {
        self.source
    }

    fn state(&self, statement: &ParsedStatement) -> Option<&RefCell<State>> {
        self.nodes
            .iter()
            .find(|node| std::ptr::eq(node.statement, statement))
            .map(|node| &node.state)
    }
}

fn collect<'e>(expression: &'e Expr, nodes: &mut Vec<Node<'e>>) {
    if let Some(statement) = expression.subquery_statement() {
        nodes.push(Node {
            statement,
            state: RefCell::new(State::New),
        });
    }
    let _: Result<(), std::convert::Infallible> = expression.try_visit_children(|child| {
        collect(child, nodes);
        Ok(())
    });
}

/// What the expression needs from the rows of a subquery.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Need {
    /// Whether there is one.
    Existence,
    /// The values of this many columns.
    Columns(usize),
}

/// The rows of `statement` for the outer row of `context`, or `None` when the
/// caller has to plan and run it for that row.
pub(super) fn rows(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
    need: Need,
) -> Result<Option<Arc<SubqueryRows>>, QueryError> {
    let (Some(state), Some(row)) = (
        context
            .subqueries
            .and_then(|subqueries| subqueries.state(statement)),
        context.outer_row,
    ) else {
        return Ok(None);
    };
    // A subquery cannot contain itself, but its evaluation may come back here.
    let Ok(mut state) = state.try_borrow_mut() else {
        return Ok(None);
    };
    if matches!(*state, State::New) {
        *state = first_state(context, statement, row, need)?;
    }
    match &mut *state {
        State::New | State::EveryRow => Ok(None),
        State::Known(rows) => Ok(Some(Arc::clone(rows))),
        State::Planned(planned) => planned.rows(context, row),
    }
}

fn first_state(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
    row: &BatchRow,
    need: Need,
) -> Result<State, QueryError> {
    match shape::of(context, statement, row, need)? {
        Some(Shape::Closed(plan)) => {
            Ok(State::Known(Arc::new(run(context, &plan, context.params)?)))
        }
        Some(Shape::Correlated(planned)) => Ok(State::Planned(planned)),
        None => Ok(State::EveryRow),
    }
}

impl Planned {
    fn rows(
        &mut self,
        context: &ExistsResolutionContext<'_>,
        row: &BatchRow,
    ) -> Result<Option<Arc<SubqueryRows>>, QueryError> {
        let Some(params) = self.outer.parameters(context, row)? else {
            return Ok(None);
        };
        if self.lookups == 0 && self.rows.is_none() {
            if let Some(keyed) = self.keyed.take() {
                self.rows = read_all(context, keyed)?;
            }
        }
        if let Some(known) = &mut self.rows {
            if let Some(rows) = known.rows(context, &params)? {
                return Ok(Some(rows));
            }
        }
        self.lookups = self.lookups.saturating_sub(1);
        match run(context, &self.lookup, &params) {
            Ok(rows) => Ok(Some(Arc::new(rows))),
            Err(error) if is_interruption(&error) => Err(error),
            // The values of the row are constants here and can be computed
            // before a condition that rules them out. The caller then runs the
            // subquery as it is written, which tells whether this is an error.
            Err(_) => Ok(None),
        }
    }
}

/// Reads the rows of every key. An error can come from a row that no outer row
/// asks for, so the subquery is then run for each outer row instead.
fn read_all(
    context: &ExistsResolutionContext<'_>,
    keyed: shape::Keyed,
) -> Result<Option<ByKey>, QueryError> {
    match ByKey::read(context, keyed) {
        Ok(rows) => Ok(rows),
        Err(error) if is_interruption(&error) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Runs a plan that mentions no outer row.
fn run(
    context: &ExistsResolutionContext<'_>,
    plan: &LogicalPlan,
    params: &[Value],
) -> Result<SubqueryRows, QueryError> {
    use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};

    let rows = run_rows(context, plan, params)?;
    let mut bytes = add(
        std::mem::size_of::<SubqueryRows>(),
        mul(
            rows.len(),
            std::mem::size_of::<Vec<Value>>() + SubqueryRows::SEARCH_BYTES_PER_ROW,
        )?,
    )?;
    for (_, value) in rows.iter().flat_map(BatchRow::entries) {
        bytes = add(
            bytes,
            add(std::mem::size_of::<Value>(), value_clone_bytes(value)?)?,
        )?;
    }
    let memory = context.controls.reserve_query_memory(bytes)?;
    let rows = rows
        .into_iter()
        .map(|row| {
            let entries = row.into_entries().into_iter();
            entries.map(|(_, value)| value).collect()
        })
        .collect();
    Ok(SubqueryRows::new(rows, Some(memory)))
}

fn run_rows(
    context: &ExistsResolutionContext<'_>,
    plan: &LogicalPlan,
    params: &[Value],
) -> Result<Vec<BatchRow>, QueryError> {
    let controls = context.controls.for_uncapped_input();
    let mut ctes = context.cte_context.copy(&controls)?;
    let env = if let Some(binding_context) = context.binding_context {
        plan_execution_env_with_binding_context(
            context.cassie,
            context.session,
            binding_context,
            context.user_functions,
            params,
            context.parameter_type_oids,
            &controls,
        )
    } else {
        plan_execution_env_with_parameter_oids(
            context.cassie,
            context.session,
            context.user_functions,
            params,
            context.parameter_type_oids,
            &controls,
        )
    };
    execute_plan_with_outer_row(&env, plan, &mut ctes, None)
}

/// The columns that a subquery takes from rows around it, when they are clear.
/// Refuses a name that no row around the subquery can answer for either.
pub(super) fn outer_names(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
) -> Result<Option<Vec<String>>, QueryError> {
    match &statement.statement {
        QueryStatement::Select(select) => names::of_outer_rows(context, select),
        _ => Ok(None),
    }
}

/// As [`outer_names`], but with the names that can be told when others cannot.
pub(super) fn seen_outer_names(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
) -> Result<OuterNames, QueryError> {
    match &statement.statement {
        QueryStatement::Select(select) => names::seen_of_outer_rows(context, select),
        _ => Ok(OuterNames::default()),
    }
}

/// Refuses to run a subquery without the row around it when a subquery inside
/// it mentions that row: the name could be taken for a column in between. As a
/// binding error does, this makes the caller run it for each row.
///
/// # Errors
/// Returns the error of an unknown column for the first such name.
pub(super) fn require_outer_row(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
) -> Result<(), QueryError> {
    let QueryStatement::Select(select) = &statement.statement else {
        return Ok(());
    };
    if context.outer_row.is_some() || !names::has_subquery(select) {
        return Ok(());
    }
    let mentioned = names::seen_of_outer_rows(context, select).map_or_default(|outer| outer.names);
    match mentioned.into_iter().next() {
        Some(name) => Err(cassie_runtime::CassieError::UndefinedColumn(name).into()),
        None => Ok(()),
    }
}

/// Whether a subquery that binds on its own mentions a row around it, which
/// only the subqueries inside it can do.
pub(super) fn mentions_outer_row(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
) -> bool {
    matches!(&statement.statement, QueryStatement::Select(select)
        if names::has_subquery(select)
            && names::of_outer_rows(context, select)
                .is_ok_and(|names| names.is_some_and(|names| !names.is_empty())))
}

/// Whether `statement` binds when values stand for the columns that it takes
/// from a row with these `fields`.
pub(super) fn binds_with_values(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
    fields: &HashSet<String>,
) -> bool {
    let QueryStatement::Select(select) = &statement.statement else {
        return false;
    };
    names::of_outer_rows(context, select)
        .ok()
        .flatten()
        .filter(|names| {
            names
                .iter()
                .all(|name| fields.contains(&ColumnIdentifierPath::stored_row_lookup_key(name)))
        })
        .is_some_and(|names| {
            let outer = Outer::new(context, select, names);
            closed_plan(context, &names::parsed(outer.with_values(select))).is_some()
        })
}

/// The plan of a statement that mentions no outer row, when it is one.
fn closed_plan(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
) -> Option<LogicalPlan> {
    plan_alone(context, statement).ok()
}

/// The plan of a statement that sees no outer row.
fn plan_alone(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let alone = ExistsResolutionContext {
        outer_row: None,
        ..*context
    };
    build_exists_logical_plan(&alone, statement)
}

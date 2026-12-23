//! Correlated `EXISTS` answered from one run of its subquery.
//!
//! `EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND v.cost > 5)` asks
//! whether `p.id` is among the persons of the visits that cost more than 5.
//! Those persons do not depend on the outer row, so they are read once and
//! each outer row is looked up among them. PostgreSQL plans such a subquery as
//! a hashed semi join.
//!
//! A subquery that needs its outer row for anything but plain equalities still
//! runs for each of them, and so does every subquery for the first few rows:
//! a single run can stop at the first match and may read an index.

use std::cell::RefCell;
use std::fmt::{self, Write};
use std::sync::Arc;

use cassie_catalog::membership::{Membership, MembershipIndex};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use super::dispatch::build_exists_logical_plan;
use super::exists_target::ExistsClauses;
use super::volatile_plan_inspection::{probe_plan, PlanProbe};
use super::{subquery_eval, BatchRow, Cassie, ExistsResolutionContext, Expr, QueryError};
use crate::planner::lateral_filter::conjuncts;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{
    BinaryOp, FunctionCall, ParsedStatement, QueryStatement, SelectItem, SelectStatement,
    SubqueryExpr, SubqueryKind,
};
use crate::types::Value;

/// Outer rows that run a subquery themselves before one run answers the rest.
const ROWS_BEFORE_KEYS: usize = 2;

/// What a statement has learned about its `EXISTS` subqueries.
#[derive(Default)]
pub(super) struct ExistsKeys(RefCell<Vec<Known>>);

struct Known {
    /// The subquery's syntax tree in text, which tells it from the others.
    subquery: String,
    _memory: QueryMemoryReservation,
    rows: usize,
    answer: Option<Answer>,
}

#[derive(Clone)]
enum Answer {
    /// Every outer row has to run the subquery.
    EachRow,
    /// The subquery does not read the outer row.
    Always(bool),
    Keyed(Arc<Keyed>),
}

/// The values for which a subquery has a row.
struct Keyed {
    /// The outer columns to look up, in the order of the index.
    outer: Vec<String>,
    index: MembershipIndex,
    _memory: QueryMemoryReservation,
}

impl Keyed {
    /// Whether the subquery has a row for `row`, or `None` when only running
    /// it can tell.
    fn holds(&self, row: &BatchRow) -> Option<bool> {
        let mut values = Vec::with_capacity(self.outer.len());
        for name in &self.outer {
            values.push(row.get(name)?.clone());
        }
        // NULL equals nothing.
        if values.iter().any(|value| matches!(value, Value::Null)) {
            return Some(false);
        }
        self.index
            .find(&values)
            .map(|found| found == Membership::Found)
    }
}

impl ExistsKeys {
    /// Counts one more outer row for `subquery` and returns what is known
    /// about it, or `None` when it is time to find out.
    fn next_row(
        &self,
        subquery: &ParsedStatement,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Answer>, QueryError> {
        let mut known = self.0.borrow_mut();
        let entry = if let Some(position) = known
            .iter()
            .position(|known| is_written_as(subquery, &known.subquery))
        {
            &mut known[position]
        } else {
            let subquery = format!("{subquery:?}");
            known.push(Known {
                _memory: controls.reserve_query_memory(subquery.capacity())?,
                subquery,
                rows: 0,
                answer: None,
            });
            known.last_mut().expect("the entry just added")
        };
        entry.rows += 1;
        if entry.answer.is_none() && entry.rows <= ROWS_BEFORE_KEYS {
            return Ok(Some(Answer::EachRow));
        }
        Ok(entry.answer.clone())
    }

    fn learn(&self, subquery: &ParsedStatement, answer: &Answer) {
        for known in self.0.borrow_mut().iter_mut() {
            if is_written_as(subquery, &known.subquery) {
                known.answer = Some(answer.clone());
            }
        }
    }
}

/// Whether the syntax tree or plan `tree` has the text `written`.
pub(super) fn is_written_as(tree: &impl fmt::Debug, written: &str) -> bool {
    struct Rest<'a>(&'a str);
    impl Write for Rest<'_> {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            self.0 = self.0.strip_prefix(part).ok_or(fmt::Error)?;
            Ok(())
        }
    }
    let mut rest = Rest(written);
    write!(rest, "{tree:?}").is_ok() && rest.0.is_empty()
}

/// Whether `subquery` has a row for the outer row of `context`, or `None` when
/// it has to run for that row.
///
/// # Errors
/// Returns an error when the statement is interrupted.
pub(super) fn answer(
    context: &ExistsResolutionContext<'_>,
    subquery: &ParsedStatement,
) -> Result<Option<bool>, QueryError> {
    let Some(row) = context.outer_row else {
        return Ok(None);
    };
    #[cfg(test)]
    if RUN_FOR_EACH_ROW.get() {
        return Ok(None);
    }
    let keys = &context.cte_context.subqueries().exists_keys;
    let answer = if let Some(answer) = keys.next_row(subquery, context.controls)? {
        answer
    } else {
        let answer = match find_answer(context, subquery) {
            Ok(answer) => answer.unwrap_or(Answer::EachRow),
            Err(error) if subquery_eval::is_interruption(&error) => return Err(error),
            // The rows that reach the failing part raise it themselves.
            Err(_) => Answer::EachRow,
        };
        keys.learn(subquery, &answer);
        answer
    };
    Ok(match answer {
        Answer::EachRow => None,
        Answer::Always(answer) => Some(answer),
        Answer::Keyed(keyed) => keyed.holds(row),
    })
}

/// Runs `subquery` for all outer rows, or returns `None` when that would not
/// answer each of them as its own run does.
fn find_answer(
    context: &ExistsResolutionContext<'_>,
    subquery: &ParsedStatement,
) -> Result<Option<Answer>, QueryError> {
    let QueryStatement::Select(select) = &subquery.statement else {
        return Ok(None);
    };
    if !select.ctes.is_empty()
        || select.set.is_some()
        || !ExistsClauses::of_select(select).target_is_irrelevant()
    {
        return Ok(None);
    }
    let alone = ExistsResolutionContext {
        outer_row: None,
        ..*context
    };
    let bound = build_exists_logical_plan(context, subquery)?;
    let split = split_filter(&alone, select, &bound);

    let mut keyed = select.clone();
    keyed.projection = split
        .keys
        .iter()
        .map(|key| column_item(&key.inner))
        .collect();
    keyed.group_by.clear();
    keyed.order.clear();
    keyed.limit = None;
    keyed.distinct = true;
    keyed.distinct_on.clear();
    keyed.filter = split
        .rest
        .into_iter()
        .cloned()
        .chain(split.keys.iter().map(|key| Expr::IsNull {
            expr: Box::new(Expr::Column(key.inner.clone())),
            negated: true,
        }))
        .reduce(|left, right| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        });
    if split.keys.is_empty() {
        keyed.projection = vec![SelectItem::Expr {
            expr: Expr::IntegerLiteral(1),
            alias: None,
        }];
        keyed.limit = Some(Expr::IntegerLiteral(1));
    }
    let keyed = ParsedStatement {
        raw_sql: subquery.raw_sql.clone(),
        statement: QueryStatement::Select(keyed),
    };
    // Whatever still names the outer row fails to bind without it.
    let plan = build_exists_logical_plan(&alone, &keyed)?;
    if !is_repeatable(alone.cassie, &plan) {
        return Ok(None);
    }

    let width = split.keys.len().max(1);
    let lookup = SubqueryExpr::new(
        SubqueryKind::Quantified {
            left: vec![Expr::Null; width],
            op: BinaryOp::Eq,
            all: false,
            membership: false,
            negated: false,
        },
        keyed,
    );
    #[cfg(test)]
    observe_run();
    let rows = subquery_eval::rows(&alone, &lookup)?;
    if split.keys.is_empty() || rows.rows.is_empty() {
        return Ok(Some(Answer::Always(!rows.rows.is_empty())));
    }
    let memory = context
        .controls
        .reserve_query_memory(MembershipIndex::bytes(&rows.rows, width)?)?;
    let Some(index) = MembershipIndex::build(&rows.rows, width, context.controls)? else {
        return Ok(None);
    };
    Ok(Some(Answer::Keyed(Arc::new(Keyed {
        outer: split.keys.into_iter().map(|key| key.outer).collect(),
        index,
        _memory: memory,
    }))))
}

fn column_item(name: &str) -> SelectItem {
    SelectItem::Expr {
        expr: Expr::Column(name.to_owned()),
        alias: None,
    }
}

/// An equality between a column of the subquery and one of the outer row.
struct Key {
    /// As the subquery writes it.
    inner: String,
    /// As the outer row names it.
    outer: String,
}

struct SplitFilter<'a> {
    keys: Vec<Key>,
    rest: Vec<&'a Expr>,
}

/// Separates the equalities with the outer row from the rest of the filter.
/// `bound` is the same subquery bound to the outer row: an equality that the
/// binder had to convert is not a plain comparison of the two columns.
fn split_filter<'a>(
    alone: &ExistsResolutionContext<'_>,
    select: &'a SelectStatement,
    bound: &LogicalPlan,
) -> SplitFilter<'a> {
    let mut split = SplitFilter {
        keys: Vec::new(),
        rest: Vec::new(),
    };
    let mut written = Vec::new();
    let mut converted = Vec::new();
    if let Some(filter) = &select.filter {
        conjuncts(filter, &mut written);
    }
    if let Some(filter) = &bound.filter {
        conjuncts(filter, &mut converted);
    }
    let same_terms = written.len() == converted.len();
    for (position, term) in written.into_iter().enumerate() {
        let key = same_terms
            .then(|| key(alone, select, term, converted[position]))
            .flatten();
        match key {
            Some(key) => split.keys.push(key),
            None => split.rest.push(term),
        }
    }
    split
}

fn key(
    alone: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
    written: &Expr,
    bound: &Expr,
) -> Option<Key> {
    let (left, right) = equal_columns(written)?;
    let (bound_left, bound_right) = equal_columns(bound)?;
    let (inner, outer) = match (scope(alone, select, left)?, scope(alone, select, right)?) {
        (Scope::Subquery, Scope::Outer) => (left, bound_right),
        (Scope::Outer, Scope::Subquery) => (right, bound_left),
        _ => return None,
    };
    Some(Key {
        inner: inner.to_owned(),
        outer: outer.to_owned(),
    })
}

pub(super) fn equal_columns(term: &Expr) -> Option<(&str, &str)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = term
    else {
        return None;
    };
    match (left.as_ref(), right.as_ref()) {
        (Expr::Column(left), Expr::Column(right)) => Some((left, right)),
        _ => None,
    }
}

enum Scope {
    Subquery,
    Outer,
}

/// Where the subquery finds `column`. A name that its own relations have
/// belongs to them, so asking the binder without an outer row decides it.
fn scope(
    alone: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
    column: &str,
) -> Option<Scope> {
    let only = ParsedStatement {
        raw_sql: String::new(),
        statement: QueryStatement::Select(Box::new(SelectStatement {
            source: select.source.clone(),
            ctes: Vec::new(),
            recursive: false,
            distinct: false,
            distinct_on: Vec::new(),
            projection: vec![column_item(column)],
            filter: None,
            group_by: Vec::new(),
            grouping_subtotal: false,
            having: None,
            order: Vec::new(),
            limit: None,
            offset: None,
            set: None,
        })),
    };
    match build_exists_logical_plan(alone, &only) {
        Ok(_) => Some(Scope::Subquery),
        Err(QueryError::Cassie(CassieError::UndefinedColumn(_))) => Some(Scope::Outer),
        Err(_) => None,
    }
}

/// Whether running `plan` once gives what running it for each row would.
pub(super) fn is_repeatable(cassie: &Cassie, plan: &LogicalPlan) -> bool {
    struct Unrepeatable;
    impl PlanProbe for Unrepeatable {
        fn function(&mut self, function: &FunctionCall) -> bool {
            crate::planner::cte_inlining::volatile_builtin_name(&function.name)
                || crate::sql::functions::function(&function.name).is_none_or(|known| {
                    crate::planner::cte_inlining::volatile_builtin(&function.name, known.id)
                })
        }

        fn unseeded_sample(&mut self) -> bool {
            true
        }

        fn unreadable_view(&mut self) -> bool {
            true
        }
    }
    !probe_plan(plan, &cassie.catalog, &mut Unrepeatable)
}

#[cfg(test)]
thread_local! {
    static RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RUN_FOR_EACH_ROW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How many `EXISTS` subqueries this thread has run.
#[cfg(test)]
fn runs() -> usize {
    RUNS.get()
}

#[cfg(test)]
fn force_a_run_for_each_row<T>(work: impl FnOnce() -> T) -> T {
    RUN_FOR_EACH_ROW.set(true);
    let result = work();
    RUN_FOR_EACH_ROW.set(false);
    result
}

#[cfg(test)]
pub(super) fn observe_run() {
    RUNS.set(RUNS.get() + 1);
}

#[cfg(test)]
#[path = "exists_keys_tests.rs"]
mod tests;

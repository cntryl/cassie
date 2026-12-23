//! The rows that a correlated subquery reads for one outer row.
//!
//! `(SELECT sum(o.total) FROM orders o WHERE o.user_id = u.id)` runs for every
//! user, and each run reads all orders to keep a few of them. The rest of the
//! subquery can only use the rows whose `user_id` equals this user's `id`, so
//! it gets just those. An index names them, or the orders are read once and
//! kept by their `user_id`.
//!
//! The subquery still applies its whole filter to the rows it gets. All that
//! matters here is that no row is missing that the filter could accept.

use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::Arc;

use cassie_catalog::membership::KeyIndex;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};
use cassie_storage::adapter::RowTraversal;

use super::exists_keys::{equal_columns, is_repeatable, is_written_as};
use super::index_read::named_rows::{rows_to_read, Reader};
use super::plan_inspection::SearchFields;
use super::source::{
    attach_outer_scope, execute_query_source_with_traversal, source_traversal, MentionedColumns,
    SourceExecutionEnv,
};
use super::{
    batch, check_timeout, settle_batches, subquery_eval, Batch, BatchRow, CteContext, Expr,
    LogicalPlan, QueryError,
};
use crate::planner::lateral_filter::conjuncts;
use crate::sql::ast::BinaryOp;
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_row_identity_column;
use crate::types::Value;

/// What reading the rows that an index names costs besides those rows, in rows
/// of a scan.
const LOOKUP_ROWS: u64 = 50;

/// The size of a table whose rows are not counted.
const UNKNOWN_ROWS: u64 = 100_000;

/// A plan that has the results of another subquery in it differs for every
/// outer row, so nothing kept for it is used again.
const MOST_PLANS: usize = 64;

/// The sources of a statement's correlated subqueries.
#[derive(Default)]
pub(super) struct CorrelatedSources(RefCell<Vec<Known>>);

struct Known {
    /// The subquery's plan in text, which tells it from the others.
    plan: String,
    _memory: QueryMemoryReservation,
    /// The rows that indexes may still name for one outer row after the other
    /// before it takes less time to read the whole source.
    rows_to_name: u64,
    parts: Parts,
}

enum Next {
    /// Use what is known so far.
    Known(Parts),
    /// Read the whole source for this row and the ones after it.
    Read,
    /// The statement has too many plans to keep any more of them.
    TooMany,
}

#[derive(Clone)]
enum Parts {
    /// Not worth it so far.
    Unread,
    /// The source has to be read for every outer row.
    Impossible,
    Read(Rc<Partition>),
}

/// The rows of a source by the values that the outer row has to equal.
struct Partition {
    /// The outer columns to look up, in the order of the index.
    outer: Vec<String>,
    /// What the source reads, which no outer row may have.
    mentioned: MentionedColumns,
    /// `None` when no row can equal any value.
    index: Option<KeyIndex<Vec<usize>>>,
    rows: Vec<BatchRow>,
    text_fields: Vec<String>,
    _memory: QueryMemoryReservation,
}

/// The rows of the source with the names of their text columns.
pub(super) type SourceRows = (Vec<Batch>, Vec<String>);

/// Loads the rows of the source of `plan` that can belong to `outer`, or
/// returns `None` when the whole source has to be read.
///
/// # Errors
/// Returns an error when a read fails or the statement is interrupted.
pub(super) fn load(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    ctes: &mut CteContext,
    outer: &BatchRow,
) -> Result<Option<SourceRows>, QueryError> {
    #[cfg(test)]
    if WHOLE_SOURCES.get() {
        return Ok(None);
    }
    let mut terms = Vec::new();
    if let Some(filter) = &plan.filter {
        conjuncts(filter, &mut terms);
    }
    let may_equal = |term: &&Expr| {
        equal_columns(term)
            .is_some_and(|(left, right)| outer.get(left).is_some() || outer.get(right).is_some())
    };
    let stops_early = matches!(source_traversal(plan), RowTraversal::VisitedRows)
        && super::source::source_pull::contains(&plan.source);
    if !terms.iter().any(may_equal)
        || stops_early
        || SearchFields::for_plan(plan, env.params).needs_corpus()
    {
        return Ok(None);
    }
    let subqueries = Rc::clone(ctes.subqueries());
    let sources = &subqueries.sources;
    let parts = match sources.next_row(env, plan)? {
        Next::Known(parts) => parts,
        Next::TooMany => return Ok(None),
        Next::Read => {
            let parts = match Partition::read(env, plan, &terms, ctes, outer) {
                Ok(partition) => {
                    partition.map_or(Parts::Impossible, |parts| Parts::Read(Rc::new(parts)))
                }
                Err(error) if subquery_eval::is_interruption(&error) => return Err(error),
                // An outer row that reaches the failing part raises it itself.
                Err(_) => Parts::Impossible,
            };
            sources.keep(plan, &parts);
            parts
        }
    };
    if let Parts::Read(partition) = parts {
        if let Some(batches) = partition.rows_for(env, outer)? {
            let batches = attach_outer_scope(batches, outer, env.controls)?;
            return Ok(Some((batches, partition.text_fields.clone())));
        }
    }
    let named = named_rows(env, plan, &terms, ctes, outer)?;
    let count = named.as_ref().map(|(batches, _)| {
        let rows = batches.iter().map(Vec::len).sum::<usize>();
        LOOKUP_ROWS.saturating_add(u64::try_from(rows).unwrap_or(u64::MAX))
    });
    sources.count(plan, count);
    let Some((batches, text_fields)) = named else {
        return Ok(None);
    };
    Ok(Some((
        attach_outer_scope(batches, outer, env.controls)?,
        text_fields,
    )))
}

impl CorrelatedSources {
    /// What to do for one more outer row of `plan`. The whole source is read
    /// when that takes as long as what the outer rows before this one read.
    fn next_row(
        &self,
        env: &SourceExecutionEnv<'_>,
        plan: &LogicalPlan,
    ) -> Result<Next, QueryError> {
        let mut known = self.0.borrow_mut();
        if let Some(known) = known.iter().find(|known| is_written_as(plan, &known.plan)) {
            return Ok(match &known.parts {
                Parts::Unread if known.rows_to_name == 0 => Next::Read,
                parts => Next::Known(parts.clone()),
            });
        }
        if known.len() == MOST_PLANS {
            return Ok(Next::TooMany);
        }
        let rows = crate::sql::physical_collection(&plan.source)
            .and_then(|table| env.cassie.approximate_row_count(env.session, table));
        let plan_text = format!("{plan:?}");
        known.push(Known {
            _memory: env.controls.reserve_query_memory(plan_text.capacity())?,
            plan: plan_text,
            rows_to_name: rows.unwrap_or(UNKNOWN_ROWS),
            parts: Parts::Unread,
        });
        Ok(Next::Known(Parts::Unread))
    }

    fn keep(&self, plan: &LogicalPlan, parts: &Parts) {
        self.update(plan, |known| known.parts = parts.clone());
    }

    /// Counts the rows that indexes named for an outer row, or `None` when
    /// all rows of the source had to be read for it.
    fn count(&self, plan: &LogicalPlan, named: Option<u64>) {
        self.update(plan, |known| {
            let rows = named.unwrap_or(known.rows_to_name);
            known.rows_to_name = known.rows_to_name.saturating_sub(rows);
        });
    }

    fn update(&self, plan: &LogicalPlan, update: impl FnOnce(&mut Known)) {
        if let Some(known) = self
            .0
            .borrow_mut()
            .iter_mut()
            .find(|known| is_written_as(plan, &known.plan))
        {
            update(known);
        }
    }
}

impl Partition {
    /// Reads the source of `plan` once for all outer rows. `None` when that
    /// would not serve another outer row than `outer`, or when no equality in
    /// `terms` can be looked up.
    fn read(
        env: &SourceExecutionEnv<'_>,
        plan: &LogicalPlan,
        terms: &[&Expr],
        ctes: &mut CteContext,
        outer: &BatchRow,
    ) -> Result<Option<Self>, QueryError> {
        let Some(mentioned) = MentionedColumns::of(&plan.source) else {
            return Ok(None);
        };
        if mentioned.belong_to(outer) || !is_repeatable(env.cassie, &source_alone(plan)) {
            return Ok(None);
        }
        let controls = env.controls.for_uncapped_input();
        let env = &SourceExecutionEnv {
            controls: &controls,
            ..*env
        };
        let (batches, text_fields) = execute_query_source_with_traversal(
            env,
            &plan.source,
            ctes,
            true,
            None,
            None,
            RowTraversal::CompleteSource,
        )?;
        let mut rows = batch::flatten_batches(batches);
        // A row in a scope finds a qualified name only under that name, so
        // these rows have to be in one to tell which columns are theirs.
        let scope = Arc::new(BatchRow::new(Vec::new()));
        for row in &mut rows {
            row.set_outer_scope(Some(Arc::clone(&scope)));
        }
        let mut partition = Self {
            outer: Vec::new(),
            mentioned,
            index: None,
            rows: Vec::new(),
            text_fields,
            _memory: controls.reserve_query_memory(0)?,
        };
        let Some(first) = rows.first() else {
            return Ok(Some(partition));
        };
        let keys = terms
            .iter()
            .filter_map(|term| {
                let (left, right) = equal_columns(term)?;
                match (first.get(left), first.get(right)) {
                    (Some(_), None) if outer.get(right).is_some() => Some((left, right)),
                    (None, Some(_)) if outer.get(left).is_some() => Some((right, left)),
                    _ => None,
                }
            })
            .collect::<Vec<_>>();
        if keys.is_empty() {
            return Ok(None);
        }
        let mut values = Vec::with_capacity(rows.len());
        let mut kept = Vec::with_capacity(rows.len());
        for row in rows.drain(..) {
            check_timeout(&controls)?;
            let mut key = Vec::with_capacity(keys.len());
            for (inner, outer) in &keys {
                let (Some(value), None) = (row.get(inner), row.get(outer)) else {
                    return Ok(None);
                };
                key.push(value.clone());
            }
            // NULL equals nothing.
            if !key.iter().any(|value| matches!(value, Value::Null)) {
                values.push(key);
                kept.push(row);
            }
        }
        if !kept.is_empty() {
            let bytes = add(
                KeyIndex::<Vec<usize>>::bytes(&values, keys.len())?,
                mul(values.len(), 4 * size_of::<usize>())?,
            )?;
            partition._memory = controls.reserve_query_memory(bytes)?;
            let index = KeyIndex::build(
                &values,
                keys.len(),
                &controls,
                |rows: &mut Vec<usize>, position| {
                    rows.push(position);
                },
            )?;
            let Some(index) = index else {
                return Ok(None);
            };
            partition.index = Some(index);
        }
        let mut kept = vec![kept];
        settle_batches(&controls, &mut kept)?;
        partition.rows = kept.pop().unwrap_or_default();
        partition.outer = keys
            .into_iter()
            .map(|(_, outer)| outer.to_owned())
            .collect();
        Ok(Some(partition))
    }

    /// The rows that can belong to `outer`. `None` when the lookup cannot tell.
    fn rows_for(
        &self,
        env: &SourceExecutionEnv<'_>,
        outer: &BatchRow,
    ) -> Result<Option<Vec<Batch>>, QueryError> {
        if self.mentioned.belong_to(outer) {
            return Ok(None);
        }
        let mut key = Vec::with_capacity(self.outer.len());
        for name in &self.outer {
            let Some(value) = outer.get(name) else {
                return Ok(None);
            };
            key.push(value.clone());
        }
        let positions = match &self.index {
            Some(index) if !key.iter().any(|value| matches!(value, Value::Null)) => {
                let Some(found) = index.find(&key) else {
                    return Ok(None);
                };
                found.map_or(&[][..], Vec::as_slice)
            }
            _ => &[][..],
        };
        let rows = positions
            .iter()
            .map(|position| self.rows[*position].clone())
            .collect::<Vec<_>>();
        let mut batches = batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE);
        settle_batches(env.controls, &mut batches)?;
        Ok(Some(batches))
    }
}

/// A plan that only reads the source of `plan`.
fn source_alone(plan: &LogicalPlan) -> LogicalPlan {
    LogicalPlan {
        command: None,
        source: plan.source.clone(),
        collection: plan.collection.clone(),
        ctes: Vec::new(),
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

/// The rows of the only table of `plan` that its indexes name once the filter
/// has the values of `outer` in place of its columns.
fn named_rows(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    terms: &[&Expr],
    ctes: &mut CteContext,
    outer: &BatchRow,
) -> Result<Option<SourceRows>, QueryError> {
    let Some(table) = crate::sql::physical_collection(&plan.source) else {
        return Ok(None);
    };
    let Some(schema) = env.cassie.catalog.get_schema(table) else {
        return Ok(None);
    };
    let is_outer = |name: &str| {
        let Ok(path) = ColumnIdentifierPath::parse(name) else {
            return false;
        };
        let belongs_to_table = match path.namespace_qualifier() {
            Some(qualifier) => super::exists_projection::source_claims(
                &plan.source,
                &qualifier.to_ascii_lowercase(),
            ),
            None => {
                let column = path.field_lookup_key();
                is_row_identity_column(&column)
                    || schema.fields.iter().any(|field| {
                        ColumnIdentifierPath::reference_matches_stored(&column, &field.name)
                    })
            }
        };
        !belongs_to_table && outer.get(name).is_some()
    };
    let mut params = env.params.to_vec();
    let known = terms
        .iter()
        .filter(|term| !term.contains_subquery())
        .map(|term| with_values(term, outer, &is_outer, &mut params))
        .collect::<Vec<_>>();
    if params.len() == env.params.len() {
        return Ok(None);
    }
    let mut query = plan.clone();
    if known.len() < terms.len() {
        // Without the whole filter, which rows come first is not known.
        query.order.clear();
        query.limit = None;
        query.offset = None;
    }
    query.filter = known.into_iter().reduce(|left, right| Expr::Binary {
        left: Box::new(left),
        op: BinaryOp::And,
        right: Box::new(right),
    });
    let rows = rows_to_read(
        env.cassie,
        env.session,
        &query,
        &params,
        (Reader::Rows, source_traversal(plan)),
        env.controls,
    )?;
    if !rows.is_named() {
        return Ok(None);
    }
    execute_query_source_with_traversal(
        env,
        &plan.source,
        ctes,
        true,
        Some(outer),
        None,
        rows.traversal(),
    )
    .map(Some)
}

/// `expr` with a parameter for every column that `is_outer`.
fn with_values(
    expr: &Expr,
    outer: &BatchRow,
    is_outer: &dyn Fn(&str) -> bool,
    params: &mut Vec<Value>,
) -> Expr {
    if let Expr::Column(name) = expr {
        if is_outer(name) {
            params.push(outer.get(name).cloned().unwrap_or(Value::Null));
            return Expr::Param(params.len() - 1);
        }
    }
    expr.map_children(|child| with_values(child, outer, is_outer, params))
}

#[cfg(test)]
thread_local! {
    static WHOLE_SOURCES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn force_whole_sources<T>(work: impl FnOnce() -> T) -> T {
    WHOLE_SOURCES.set(true);
    let result = work();
    WHOLE_SOURCES.set(false);
    result
}

#[cfg(test)]
#[path = "correlated_source_tests.rs"]
mod tests;

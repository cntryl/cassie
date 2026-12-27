//! Reading only the rows of a table that its indexes name.
//!
//! A reader that applies the whole filter to every row it gets works the same
//! on a part of the table, as long as that has every row the filter accepts.

use std::collections::BTreeSet;
use std::sync::Arc;

use cassie_storage::adapter::{NamedRows, RowTraversal};

use super::candidates::{candidates_for, search, FetchCost};
use super::ordered_rows::FirstRows;
use super::{Cassie, CassieSession, Expr, LogicalPlan, QueryError, QueryExecutionControls, Value};
use crate::catalog::collections::CollectionStorageMode;
use crate::catalog::CatalogQueryIndexes;
use crate::executor::execution::scalar_equality_probe::ControlledScalarCandidates;
use crate::executor::execution::source::indexes_that_can_name_joined_rows;
use crate::sql::ast::{BinaryOp, QuerySource};
use crate::sql::ColumnIdentifierPath;

/// How a reader gets the values of its rows, which decides how much of a table
/// it reads in the time that fetching one named row takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::executor::execution) enum Reader {
    /// It decodes every row.
    Rows,
    /// It reads columns, which the lane cache can hold.
    Columns,
}

impl Reader {
    /// The most rows that are worth naming, by the size of the table.
    pub(in crate::executor::execution) fn fetch_cost(self) -> FetchCost {
        match self {
            Self::Rows => FetchCost {
                scanned_rows: 3,
                entries: 8,
                least: 128,
                most: usize::MAX,
            },
            Self::Columns => FetchCost {
                scanned_rows: 64,
                entries: 3,
                least: 0,
                most: 4096,
            },
        }
    }
}

/// Reading `COLUMNS` of fewer rows than this takes less time than an index does.
const LEAST_COLUMN_ROWS: u64 = 1024;

/// So few rows are fetched and sorted without looking for the first ones in the
/// order of an index.
const FEW: usize = 64;

/// The rows a reader should get.
pub(in crate::executor::execution) struct RowSelection {
    named: Option<Arc<NamedRows>>,
    otherwise: RowTraversal<'static>,
}

impl RowSelection {
    pub(in crate::executor::execution) fn every(otherwise: RowTraversal<'static>) -> Self {
        Self {
            named: None,
            otherwise,
        }
    }

    pub(in crate::executor::execution) fn named(
        rows: Arc<NamedRows>,
        otherwise: RowTraversal<'static>,
    ) -> Self {
        Self {
            named: Some(rows),
            otherwise,
        }
    }

    pub(in crate::executor::execution) fn traversal(&self) -> RowTraversal<'_> {
        self.named
            .as_ref()
            .map_or(self.otherwise, RowTraversal::Named)
    }

    pub(in crate::executor::execution) fn is_named(&self) -> bool {
        self.named.is_some()
    }
}

/// The rows that a reader of the only table of `plan` should get to apply the
/// filter of `plan` to: those that indexes name, when they are few enough.
pub(in crate::executor::execution) fn rows_to_read(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    (reader, otherwise): (Reader, RowTraversal<'static>),
    controls: &QueryExecutionControls,
) -> Result<RowSelection, QueryError> {
    let every_row = RowSelection::every(otherwise);
    let Some((table, filter)) = filtered_table(cassie, plan) else {
        return Ok(every_row);
    };
    if !cassie.reads_one_statement_view(session, table, controls)
        || reader == Reader::Columns
            && cassie
                .approximate_row_count(session, table)
                .is_some_and(|rows| {
                    rows < LEAST_COLUMN_ROWS
                        && (rows <= FEW as u64 || !names_one_row(cassie, table, filter))
                })
    {
        controls.record_row_choice(table, None);
        return Ok(every_row);
    }
    let candidates = search(
        cassie,
        session,
        table,
        (filter, params),
        reader.fetch_cost(),
        controls,
        |search, conditions| {
            if reader == Reader::Rows {
                if let Some(query) = FirstRows::of(search, plan, filter, params) {
                    let few = query.needed.saturating_mul(2).max(FEW).min(search.most);
                    let memory = controls.request_memory();
                    let before = memory.budget_refusal_revision();
                    match search.first_rows(&query, conditions, few) {
                        Err(QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(_)))
                            if memory.budget_refusal_revision() != before =>
                        {
                            // Release the failed attempt and let the ordinary
                            // reader stream the table without another probe.
                            controls.check_interruption()?;
                            controls.record_page_path("collection_scan", 0, "ordered_memory_limit");
                            return Ok(None);
                        }
                        result => {
                            if let Some(rows) = result? {
                                return Ok(Some(rows));
                            }
                        }
                    }
                }
            }
            let rows = search.rows_of_all(conditions, &[], search.most)?.rows();
            if let Some(rows) = &rows {
                if let Some(page) = controls.ordered_page() {
                    controls.record_page_path("index_candidates", rows.ids.len(), page.fallback);
                }
            }
            Ok(rows)
        },
    )?;
    controls.record_row_choice(table, candidates.as_ref().map(|rows| rows.ids.len()));
    let Some(candidates) = candidates else {
        return Ok(every_row);
    };
    Ok(RowSelection::named(
        named_rows(cassie, table, candidates),
        otherwise,
    ))
}

/// The rows of `table` that its indexes name for `filter`, when they are few
/// enough to read them instead of the whole table.
pub(in crate::executor::execution) fn named_by_indexes(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    filter: (&Expr, &[Value]),
    controls: &QueryExecutionControls,
) -> Result<Option<Arc<NamedRows>>, QueryError> {
    if !is_readable_by_id(cassie, table)
        || !cassie.reads_one_statement_view(session, table, controls)
    {
        controls.record_row_choice(table, None);
        return Ok(None);
    }
    let cost = Reader::Rows.fetch_cost();
    let candidates = candidates_for(cassie, session, table, filter, cost, controls)?;
    controls.record_row_choice(table, candidates.as_ref().map(|rows| rows.ids.len()));
    Ok(candidates.map(|candidates| named_rows(cassie, table, candidates)))
}

fn named_rows(
    cassie: &Cassie,
    table: &str,
    candidates: ControlledScalarCandidates,
) -> Arc<NamedRows> {
    cassie
        .runtime
        .record_read_path_index_candidates(table, candidates.ids.len());
    let memory = candidates
        .memory
        .into_iter()
        .map(cassie_runtime::controls::QueryMemoryReservation::into_core)
        .collect();
    Arc::new(NamedRows::new(candidates.ids.into_iter().collect(), memory))
}

/// The indexes that can name the rows to read for the filter of `plan`. How
/// many rows they name decides whether a reader uses them.
pub(crate) fn indexes_that_can_name_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<BTreeSet<String>, QueryError> {
    if matches!(plan.source, QuerySource::Join { .. }) {
        return indexes_that_can_name_joined_rows(cassie, session, plan, params, controls);
    }
    let Some((table, filter)) = filtered_table(cassie, plan) else {
        return Ok(BTreeSet::new());
    };
    indexes_for(
        cassie,
        session,
        table,
        (filter, params),
        Some(plan),
        controls,
    )
}

/// The indexes that can name rows of `table` for `filter`, or the first rows
/// of `ordered`.
pub(in crate::executor::execution) fn indexes_for(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    (filter, params): (&Expr, &[Value]),
    ordered: Option<&LogicalPlan>,
    controls: &QueryExecutionControls,
) -> Result<BTreeSet<String>, QueryError> {
    search(
        cassie,
        session,
        table,
        (filter, params),
        Reader::Rows.fetch_cost(),
        controls,
        |search, conditions| {
            let mut indexes = search.indexes_for(conditions, &[])?;
            let first_rows = ordered.and_then(|plan| FirstRows::of(search, plan, filter, params));
            if let Some(query) = first_rows {
                indexes.extend(search.ordered_index(&query, conditions)?);
            }
            Ok(Some(indexes))
        },
    )
    .map(Option::unwrap_or_default)
}

/// The only table that `plan` reads, when its rows can be read by their ids,
/// and the filter on it.
fn filtered_table<'a>(cassie: &Cassie, plan: &'a LogicalPlan) -> Option<(&'a str, &'a Expr)> {
    let filter = plan.filter.as_ref()?;
    let table = crate::sql::physical_collection(&plan.source)?;
    is_readable_by_id(cassie, table).then_some((table, filter))
}

/// Whether `filter` has a constant for each column of a unique index, so that
/// an index finds the row at once in a table of any size.
fn names_one_row(cassie: &Cassie, table: &str, filter: &Expr) -> bool {
    let mut terms = Vec::new();
    crate::planner::lateral_filter::conjuncts(filter, &mut terms);
    let columns = terms.into_iter().filter_map(constant_column);
    let columns = columns.collect::<Vec<_>>();
    if columns.is_empty() {
        return false;
    }
    cassie
        .catalog
        .list_query_indexes(table)
        .iter()
        .any(|index| {
            let fields = index.normalized_fields();
            index.unique
                && index.predicate.is_none()
                && index.expressions.is_empty()
                && !fields.is_empty()
                && fields
                    .iter()
                    .all(|field| columns.contains(&ColumnIdentifierPath::stored_field_key(field)))
        })
}

/// The key of the column that `term` compares with a constant for equality.
fn constant_column(term: &Expr) -> Option<String> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = term
    else {
        return None;
    };
    let is_constant = |expr: &Expr| {
        let mut names = Vec::new();
        crate::planner::lateral_filter::simple_columns(expr, &mut names) && names.is_empty()
    };
    let name = match (left.as_ref(), right.as_ref()) {
        (Expr::Column(name), other) | (other, Expr::Column(name)) if is_constant(other) => name,
        _ => return None,
    };
    let path = ColumnIdentifierPath::parse(name).ok()?;
    Some(path.field_lookup_key())
}

/// Whether `table` stores rows that can be read by their ids.
pub(in crate::executor::execution) fn is_readable_by_id(cassie: &Cassie, table: &str) -> bool {
    let catalog = &cassie.catalog;
    catalog.collection_storage_mode(table) == Some(CollectionStorageMode::RowStore)
        && crate::catalog::virtual_views::schema(table).is_none()
        && catalog.get_view(table).is_none()
        && catalog.get_materialized_projection(table).is_none()
}

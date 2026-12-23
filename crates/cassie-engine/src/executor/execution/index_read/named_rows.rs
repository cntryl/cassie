//! Reading only the rows of a table that its indexes name.
//!
//! A reader that applies the whole filter to every row it gets works the same
//! on a part of the table, as long as that has every row the filter accepts.

use std::collections::BTreeSet;
use std::sync::Arc;

use cassie_storage::adapter::{NamedRows, RowTraversal};

use super::candidates::{search, FetchCost};
use super::ordered_rows::FirstRows;
use super::{Cassie, CassieSession, Expr, LogicalPlan, QueryError, QueryExecutionControls, Value};
use crate::catalog::collections::CollectionStorageMode;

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
                .is_some_and(|rows| rows < LEAST_COLUMN_ROWS)
    {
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
                    let rows = search.rows_of_all(conditions, &[], few)?.rows();
                    if rows.is_some() {
                        return Ok(rows);
                    }
                    let rows = search.first_rows(&query, conditions)?;
                    if rows.is_some() {
                        return Ok(rows);
                    }
                }
            }
            Ok(search.rows_of_all(conditions, &[], search.most)?.rows())
        },
    )?;
    let Some(candidates) = candidates else {
        return Ok(every_row);
    };
    cassie
        .runtime
        .record_read_path_index_candidates(table, candidates.ids.len());
    let memory = candidates
        .memory
        .into_iter()
        .map(cassie_runtime::controls::QueryMemoryReservation::into_core)
        .collect();
    Ok(RowSelection {
        named: Some(Arc::new(NamedRows::new(
            candidates.ids.into_iter().collect(),
            memory,
        ))),
        otherwise,
    })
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
    let Some((table, filter)) = filtered_table(cassie, plan) else {
        return Ok(BTreeSet::new());
    };
    search(
        cassie,
        session,
        table,
        (filter, params),
        Reader::Rows.fetch_cost(),
        controls,
        |search, conditions| {
            let mut indexes = search.indexes_for(conditions, &[])?;
            if let Some(query) = FirstRows::of(search, plan, filter, params) {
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
    let catalog = &cassie.catalog;
    let is_readable = catalog.collection_storage_mode(table)
        == Some(CollectionStorageMode::RowStore)
        && crate::catalog::virtual_views::schema(table).is_none()
        && catalog.get_view(table).is_none()
        && catalog.get_materialized_projection(table).is_none();
    is_readable.then_some((table, filter))
}

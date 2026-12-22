//! The stored tables whose rows alone decide a plan's result.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::plan_inspection::plan_uses_function_including_views;
use super::volatile_plan_inspection::{probe_plan, PlanProbe};
use crate::catalog::{Catalog, CollectionMeta, IndexKind};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{FunctionCall, IdentifierPath};

/// Storage relation ids of the tables in `database` that `plan` reads, views
/// followed, or `None` when anything but their rows and the catalog can change
/// its result: a user function, a system function, a maintained output, a
/// search index or rows outside the heap.
pub(crate) fn plan_table_reads(
    plan: &LogicalPlan,
    catalog: &Catalog,
    database: &str,
) -> Option<Arc<[u64]>> {
    if catalog
        .list_functions()
        .iter()
        .any(|function| plan_uses_function_including_views(plan, &function.name, catalog))
    {
        return None;
    }
    let mut reads = TableReads {
        catalog,
        database,
        relations: BTreeSet::new(),
    };
    (!probe_plan(plan, catalog, &mut reads)).then(|| reads.relations.into_iter().collect())
}

/// Collects tables, and stops at the first read it cannot attribute to one.
struct TableReads<'a> {
    catalog: &'a Catalog,
    database: &'a str,
    relations: BTreeSet<u64>,
}

impl TableReads<'_> {
    /// Whether `name` may belong to the statement's database. A name stored
    /// without one belongs to whichever database reads it.
    fn is_here(&self, name: &str) -> bool {
        crate::catalog::relation_database_name(name)
            .is_none_or(|database| database.eq_ignore_ascii_case(self.database))
    }

    /// Adds the table `name`, or answers `false` when more than its rows
    /// decide what a statement reads from it. A view adds nothing itself: the
    /// walk goes on to its body.
    fn record(&mut self, name: &str) -> bool {
        if self.catalog.get_view(name).is_some() {
            return true;
        }
        self.catalog
            .get_collection(name)
            .filter(|table| table.name.eq_ignore_ascii_case(name))
            .and_then(|table| self.heap_relation(&table))
            .is_some_and(|relation| {
                self.relations.insert(relation);
                true
            })
    }

    /// `table`'s relation id when a statement reads nothing of it but its
    /// committed heap rows.
    fn heap_relation(&self, table: &CollectionMeta) -> Option<u64> {
        let maintained = self.catalog.is_materialized_projection(&table.name)
            || self
                .catalog
                .materialized_projection_for_output(&table.name)
                .is_some()
            || self.catalog.get_rollup(&table.name).is_some()
            || !self.catalog.list_rollups_for_source(&table.name).is_empty();
        // A search index is built apart from the rows and may be approximate.
        let searched = || {
            self.catalog.list_indexes(&table.name).iter().any(|index| {
                matches!(
                    index.kind,
                    IndexKind::FullText | IndexKind::Vector | IndexKind::Hybrid
                )
            })
        };
        let heap = table.storage_id != 0 && !table.storage_mode.uses_column_store_storage();
        (heap && !maintained && !searched()).then_some(table.storage_id)
    }
}

impl PlanProbe for TableReads<'_> {
    fn function(&mut self, function: &FunctionCall) -> bool {
        !depends_on_arguments_alone(&function.name)
    }

    fn relation(&mut self, name: &IdentifierPath) -> bool {
        if crate::catalog::relation_database_name(name).is_some() {
            return !(self.is_here(name) && self.record(name));
        }
        // A short name in a stored view body may mean any relation it matches.
        let matches = self.catalog.matching_relation_names(name);
        matches.is_empty()
            || matches
                .iter()
                .any(|name| self.is_here(name) && !self.record(name))
    }

    fn table_function(&mut self, function: &FunctionCall) -> bool {
        use cassie_sql::table_sources::{is_series, is_unnest};
        !is_unnest(&function.name) && !is_series(&function.name)
    }

    fn unseeded_sample(&mut self) -> bool {
        true
    }

    fn unreadable_view(&mut self) -> bool {
        true
    }
}

/// Whether a builtin's result follows from its arguments, unlike a function
/// that reports on the catalog, storage or session.
fn depends_on_arguments_alone(name: &str) -> bool {
    const SYSTEM_PREFIXES: [&str; 6] = ["pg_", "to_reg", "has_", "current_", "obj_", "col_"];
    let Some(function) = crate::sql::functions::function(name) else {
        return false;
    };
    let local = function.name.rsplit('.').next().unwrap_or(function.name);
    local != "format_type"
        && !SYSTEM_PREFIXES
            .iter()
            .any(|prefix| local.starts_with(prefix))
}

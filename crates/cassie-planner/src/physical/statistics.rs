//! The table statistics a plan's estimates came from, and how long they hold.

use std::collections::HashMap;
use std::hash::BuildHasher;

use cassie_core::catalog::scope::name_matches;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_sql::ast::QuerySource;
use serde::{Deserialize, Serialize};

use super::LogicalPlan;

/// Rows a table may gain or lose before its plans are worth choosing again:
/// this many, plus a tenth of its rows. `PostgreSQL` analyzes a table again
/// after the same amount of change.
const SETTLED_ROWS: u64 = 50;
const SETTLED_SHARE: u64 = 10;

/// What a plan's estimates assumed about one table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedStatistics {
    collection: String,
    /// `None` when the planner had no usable statistics for the table.
    basis: Option<Basis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Basis {
    rows: u64,
    /// The generation the table's field and index samples were built at, or
    /// `None` when it had only a row count.
    samples: Option<u64>,
}

impl Basis {
    fn of(stats: &CollectionCardinalityStats) -> Option<Self> {
        stats.hydrated.then_some(Self {
            rows: stats.row_count,
            samples: (!stats.fields.is_empty() || !stats.indexes.is_empty())
                .then_some(stats.built_generation),
        })
    }

    fn holds_for(self, current: Self) -> bool {
        self.samples == current.samples
            && self.rows.abs_diff(current.rows) <= SETTLED_ROWS + self.rows / SETTLED_SHARE
    }
}

impl PlannedStatistics {
    /// The statistics `plan` is estimated from: those of the tables it scans.
    pub(super) fn of_plan<A, S: BuildHasher>(
        plan: &LogicalPlan<A>,
        statistics: &HashMap<String, CollectionCardinalityStats, S>,
    ) -> Vec<Self> {
        let mut collections = Vec::new();
        scanned_collections(&plan.source, &mut collections);
        Self::from_collections(collections, statistics)
    }

    /// Replace the direct FROM list for plans that contain nested sources.
    /// Reuse the same reachability and shadowing rules as execution.
    ///
    /// # Errors
    ///
    /// Returns an interruption, depth or allocation error from the scope walk.
    pub fn track_nested_reads<A, S: BuildHasher>(
        dependencies: &mut Vec<Self>,
        select: &crate::SelectParts<'_, A>,
        statistics: &HashMap<String, CollectionCardinalityStats, S>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if select.ctes.is_empty() && select.set.is_none() && !has_subquery(select.source) {
            return Ok(());
        }
        // The depth limit is a ceiling, not a requirement to allocate a
        // full CTE stack for a two-branch set or a single derived source.
        let mut walk = crate::Walk {
            scopes: Vec::new(),
            scope_memory: controls.reserve_query_memory(0)?,
            controls,
            collections: Some((Vec::new(), controls.reserve_query_memory(0)?)),
        };
        walk.select(select, 0)?;
        if let Some((collections, _memory)) = walk.collections {
            *dependencies = Self::from_collections(collections, statistics);
        }
        Ok(())
    }

    fn from_collections<S: BuildHasher>(
        mut collections: Vec<&str>,
        statistics: &HashMap<String, CollectionCardinalityStats, S>,
    ) -> Vec<Self> {
        collections.sort_unstable();
        collections.dedup();
        collections
            .into_iter()
            .map(|collection| {
                let stored = statistics.get_key_value(collection).or_else(|| {
                    statistics
                        .iter()
                        .find(|(stored, _)| name_matches(stored, collection))
                });
                Self {
                    collection: stored.map_or(collection, |(name, _)| name).to_owned(),
                    basis: stored.and_then(|(_, stats)| Basis::of(stats)),
                }
            })
            .collect()
    }

    /// Whether planning over `statistics` would still start from about the
    /// same estimates for this table.
    #[must_use]
    pub fn hold_in<S: BuildHasher>(
        &self,
        statistics: &HashMap<String, CollectionCardinalityStats, S>,
    ) -> bool {
        match (
            self.basis,
            statistics.get(&self.collection).and_then(Basis::of),
        ) {
            (Some(planned), Some(current)) => planned.holds_for(current),
            (planned, current) => planned.is_none() && current.is_none(),
        }
    }
}

fn has_subquery<A>(source: &QuerySource<A>) -> bool {
    match source {
        QuerySource::Subquery { .. } => true,
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            has_subquery(source)
        }
        QuerySource::Join { left, right, .. } => has_subquery(left) || has_subquery(right),
        _ => false,
    }
}

fn scanned_collections<'a, A>(source: &'a QuerySource<A>, collections: &mut Vec<&'a str>) {
    match source {
        QuerySource::Collection(name) => collections.push(name),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            scanned_collections(source, collections);
        }
        QuerySource::Join { left, right, .. } => {
            scanned_collections(left, collections);
            scanned_collections(right, collections);
        }
        QuerySource::Values { .. }
        | QuerySource::Subquery { .. }
        | QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::SingleRow => {}
    }
}

#[cfg(test)]
#[path = "statistics_tests.rs"]
mod tests;

//! The fact rows an index anchor selects, for a typed read by key.

use super::anchor::{self, Seek};
use super::{Chain, POINT_READ_SCAN_RATIO};
use crate::catalog::IndexMeta;
use crate::executor::execution::source::SourceExecutionEnv;
use crate::executor::QueryError;
use crate::planner::logical::LogicalPlan;

/// A point read of an index-selected row costs about this many rows of a
/// sequential typed lane scan; both decode through the same lane proof.
const TYPED_POINT_READ_SCAN_RATIO: u64 = 16;

/// Rows of a plan's first relation that its index anchor selects.
pub(in crate::executor::execution) struct SelectedRows {
    /// The first relation's collection.
    pub(in crate::executor::execution) collection: String,
    /// Selected row IDs, in source order, without duplicates.
    pub(in crate::executor::execution) ids: Vec<String>,
    index: IndexMeta,
    seek: Seek,
    entries: usize,
    _memory: cassie_core::request::RequestMemoryReservation,
}

impl SelectedRows {
    /// Records the index read that selected these rows, as a seek records it.
    pub(in crate::executor::execution) fn record(&self, env: &SourceExecutionEnv<'_>) {
        let runtime = &env.cassie.runtime;
        let (collection, name) = (self.collection.as_str(), self.index.name.as_str());
        match self.seek {
            Seek::Equality(_) | Seek::Pair(..) => {
                runtime.record_read_path_index_seek(collection, self.entries, name);
            }
            Seek::Prefix(_) => runtime.record_read_path_prefix_scan(collection, self.entries, name),
            Seek::Range { .. } => {
                runtime.record_read_path_range_scan(collection, self.entries, name);
            }
        }
    }
}

/// The rows of the plan's first relation that its index anchor selects, when
/// reading them by key costs less than a typed scan of the whole relation.
/// Reads index entries only, never rows; `None` leaves the relation to a scan.
pub(in crate::executor::execution) fn selective_first_relation_rows(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<SelectedRows>, QueryError> {
    let limits = env.cassie.runtime.limits();
    if env.session.is_none()
        || limits.vectorized_joins_enabled
        || limits.operator_switching_enabled.is_enabled()
    {
        return Ok(None);
    }
    let Some(chain) = Chain::from_plan(env, plan) else {
        return Ok(None);
    };
    let Some(anchor) = chain.anchor.as_ref() else {
        return Ok(None);
    };
    if !chain.uses_statement_snapshot(env)? {
        return Ok(None);
    }
    let rows = |collection: &str| {
        env.cassie
            .catalog
            .get_cardinality_stats(collection)
            .filter(|stats| stats.hydrated)
            .map(|stats| stats.row_count)
    };
    let Some(fact_rows) = rows(chain.first.collection) else {
        return Ok(None);
    };
    // A typed scan reads every relation once; reading the selected fact rows
    // by key instead pays off below this many entries.
    let limit = fact_rows / TYPED_POINT_READ_SCAN_RATIO;
    // Count before collecting: a declined selection then decodes no entry.
    if limit == 0 || !anchor.visits_fewer_than(env, limit)? {
        return Ok(None);
    }
    let (mut ids, memory) = anchor.row_ids(env)?.into_parts();
    let entries = ids.len();
    // The typed read still scans every dimension whole, where the chain
    // probes each one per selected row: keep a large dimension on the chain.
    let mut dimension_rows = 0_u64;
    for probe in &chain.probes {
        let Some(count) = rows(probe.relation.collection) else {
            return Ok(None);
        };
        dimension_rows = dimension_rows.saturating_add(count);
    }
    let entries_u64 = u64::try_from(entries).unwrap_or(u64::MAX);
    let probes = u64::try_from(chain.probes.len()).unwrap_or(u64::MAX);
    let typed = entries_u64
        .saturating_mul(TYPED_POINT_READ_SCAN_RATIO)
        .saturating_add(dimension_rows);
    let chained = entries_u64
        .saturating_mul(POINT_READ_SCAN_RATIO)
        .saturating_mul(probes.saturating_add(1));
    // No selected row needs no read at all.
    if entries > 0 && typed >= chained {
        return Ok(None);
    }
    // Heap sources enumerate lexical row IDs; restore that order so
    // order-sensitive aggregates fold exactly as a scan folds them.
    anchor::restore_order(&mut ids, env.controls)?;
    ids.dedup();
    Ok(Some(SelectedRows {
        collection: chain.first.collection.to_owned(),
        ids,
        index: anchor.index.clone(),
        seek: anchor.seek,
        entries,
        _memory: memory,
    }))
}

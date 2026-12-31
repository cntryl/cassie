//! Group aggregates worked out from the stored group and the changed rows.

use std::mem::size_of;

use super::{group_for_payload, Cassie, QueryError};
use crate::catalog::RollupMeta;
use cassie_maintenance::rollups::group_delta::{changed_aggregates, AggregateChange, GroupValue};
use cassie_maintenance::rollups::group_payload::aggregate_input;
use cassie_maintenance::rollups::incremental::{
    AffectedGroups, AggregateInput, AggregateKind, AggregateOutput, AggregateSpec, GroupKey,
};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_storage::adapter::documents::RollupSourceChangeReport;

/// The changes of every aggregate, for each affected group in key order.
pub(super) struct GroupChanges {
    changes: Vec<AggregateChange>,
    aggregates: usize,
    not_null: std::sync::Arc<std::collections::BTreeSet<String>>,
    _memory: QueryMemoryReservation,
}

impl GroupChanges {
    /// Reads the report once. `None` when a row names no affected group.
    pub(super) fn collect(
        cassie: &Cassie,
        meta: &RollupMeta,
        report: &RollupSourceChangeReport,
        groups: &AffectedGroups,
        aggregates: &[AggregateSpec],
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        let Some(width) = super::bucket_seconds(meta) else {
            return Ok(None);
        };
        let overflow = || QueryError::General("incremental rollup admission overflow".to_owned());
        let count = groups
            .deltas()
            .len()
            .checked_mul(aggregates.len())
            .ok_or_else(overflow)?;
        let bytes = count
            .checked_mul(size_of::<AggregateChange>())
            .and_then(|bytes| {
                bytes.checked_add(groups.deltas().len().checked_mul(size_of::<&GroupKey>())?)
            })
            .ok_or_else(overflow)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let keys = groups.deltas().keys().collect::<Vec<_>>();
        let mut changes = vec![AggregateChange::default(); count];
        for row in &report.rows {
            for (image, added) in [(&row.before, false), (&row.after, true)] {
                let Some(image) = image else { continue };
                let Some(position) = group_for_payload(image, meta, width)
                    .and_then(|group| keys.binary_search(&&group).ok())
                else {
                    return Ok(None);
                };
                let start = position * aggregates.len();
                for (change, aggregate) in changes[start..].iter_mut().zip(aggregates) {
                    let (AggregateKind::Sum(field)
                    | AggregateKind::Min(field)
                    | AggregateKind::Max(field)) = &aggregate.kind
                    else {
                        continue;
                    };
                    // A report from before this rollup existed lacks its fields.
                    let input = image
                        .get(field)
                        .map_or(AggregateInput::NonInteger, |value| {
                            aggregate_input(Some(value))
                        });
                    if added {
                        change.add(input);
                    } else {
                        change.remove(input);
                    }
                }
            }
        }
        Ok(Some(Self {
            changes,
            aggregates: aggregates.len(),
            not_null: cassie.catalog.not_null_fields(&meta.source_collection),
            _memory: memory,
        }))
    }

    /// The aggregates of the group at `position`, which holds `row_count` rows.
    /// `None` when its source rows have to be read, as for a group that has no
    /// stored row: it is new, or its row was lost.
    pub(super) fn aggregates(
        &self,
        position: usize,
        aggregates: &[AggregateSpec],
        stored: Option<&serde_json::Value>,
        row_count: i64,
    ) -> Option<Vec<AggregateOutput>> {
        let stored = stored?;
        let start = position.checked_mul(self.aggregates)?;
        changed_aggregates(
            aggregates,
            self.changes
                .get(start..start.checked_add(self.aggregates)?)?,
            row_count,
            |alias| match stored.get(alias) {
                None | Some(serde_json::Value::Null) => GroupValue::Null,
                Some(value) => value
                    .as_i64()
                    .map_or(GroupValue::Unknown, GroupValue::Integer),
            },
            |field| {
                !self
                    .not_null
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(field))
            },
        )
    }
}

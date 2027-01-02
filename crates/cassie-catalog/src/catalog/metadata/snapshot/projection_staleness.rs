//! Install a native projection status update without replacing a newer route.

use super::{Catalog, ExactMetadataEq};
use crate::catalog::{
    MaterializedProjectionState, ProjectionFreshness, ProjectionKind, ProjectionMeta,
};
use cassie_runtime::controls::QueryExecutionControls;

impl Catalog {
    /// Takes the record of each table from `live` unless the pending change
    /// stores one. A statement that only loads records again can hold one from
    /// before the table's hashes were completed (#2794).
    pub fn keep_live_table_records(&self, live: &Self, stores: impl Fn(&str) -> bool) {
        // One lock at a time: other catalog writers take them in another order.
        let live_records = live.state.projections().read();
        let completed = self
            .state
            .projections()
            .read()
            .iter()
            .filter(|(_, record)| record.materialized.is_none())
            .filter_map(|(name, record)| {
                let current = live_records.get(name)?;
                let (before, after) = (&record.hashes.root, &current.hashes.root);
                let completed = before.state != after.state
                    || before.digest != after.digest
                    || before.last_computed_ms != after.last_computed_ms;
                (completed && current.materialized.is_none() && !stores(name))
                    .then(|| (name.clone(), current.clone()))
            })
            .collect::<Vec<_>>();
        drop(live_records);
        for (name, record) in completed {
            let table = |catalog: &Self| {
                let collections = catalog.state.collections().read();
                collections.get(&name).map(|table| table.storage_id)
            };
            if table(self).is_some() && table(self) == table(live) {
                self.state.projections().write().insert(name, record);
            }
        }
    }

    pub fn publish_materialized_projection_stale_mark(
        &self,
        collection: &str,
        mut previous: ProjectionMeta,
        mut updated: ProjectionMeta,
        controls: &QueryExecutionControls,
    ) {
        // Native publication canonicalizes this field. Embedded catalogs can
        // still use the exact unscoped key that selected this projection.
        if previous.collection != collection {
            collection.clone_into(&mut previous.collection);
            collection.clone_into(&mut updated.collection);
        }
        let mut projections = self.state.projections().write();
        let Some(current) = projections.get_mut(collection).filter(|current| {
            current
                .exact_eq(&previous, &super::SnapshotCaptureControls(controls))
                .unwrap_or(false)
        }) else {
            // A generic publisher may have installed a new definition or
            // active version while the durable stale mark was finishing.
            self.bump_version();
            return;
        };
        let repeated = previous.kind == ProjectionKind::Materialized
            && previous.freshness == ProjectionFreshness::Stale
            && previous
                .materialized
                .as_ref()
                .is_some_and(|definition| definition.state == MaterializedProjectionState::Stale);
        *current = updated;
        if repeated {
            self.bump_maintenance_version();
        } else {
            self.bump_version();
        }
    }
}

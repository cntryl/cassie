//! Install a native projection status update without replacing a newer route.

use super::{Catalog, ExactMetadataEq};
use crate::catalog::{
    MaterializedProjectionState, ProjectionFreshness, ProjectionKind, ProjectionMeta,
};
use cassie_runtime::controls::QueryExecutionControls;

impl Catalog {
    pub(crate) fn publish_materialized_projection_stale_mark(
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

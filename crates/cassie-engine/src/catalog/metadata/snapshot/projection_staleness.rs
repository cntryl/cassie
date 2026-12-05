//! Install a native projection status update without replacing a newer route.

use super::{Catalog, ExactMetadataEq};
use crate::catalog::{
    MaterializedProjectionState, ProjectionFreshness, ProjectionKind, ProjectionMeta,
};
use crate::runtime::QueryExecutionControls;

impl Catalog {
    pub(crate) fn publish_materialized_projection_stale_mark(
        &self,
        previous: &ProjectionMeta,
        updated: ProjectionMeta,
        controls: &QueryExecutionControls,
    ) {
        let mut projections = self.projections.write();
        let Some(current) = projections
            .get_mut(&previous.collection)
            .filter(|current| current.exact_eq(previous, controls).unwrap_or(false))
        else {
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

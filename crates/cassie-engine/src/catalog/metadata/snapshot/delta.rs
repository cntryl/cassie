//! Compose a detached catalog with only the transaction's own published-map changes.

use std::sync::Arc;

use super::{CaptureBoundary, Catalog, ControlledCatalogSnapshot};
use cassie_catalog::state::capture;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

impl Catalog {
    /// Inputs are stable under the caller's publication/session ownership.
    /// `self` chooses the initial SQL view or the current descriptor view.
    pub(crate) fn snapshot_with_delta(
        &self,
        base: &Self,
        overlay: &Self,
        controls: &QueryExecutionControls,
    ) -> Result<Arc<ControlledCatalogSnapshot>, CassieError> {
        self.snapshot_with_delta_observer(base, overlay, controls, |_| {})
    }

    pub(super) fn snapshot_with_delta_observer(
        &self,
        base: &Self,
        overlay: &Self,
        controls: &QueryExecutionControls,
        observer: impl FnMut(CaptureBoundary),
    ) -> Result<Arc<ControlledCatalogSnapshot>, CassieError> {
        let (state, memory) = capture::capture_delta_snapshot(
            &self.state,
            &base.state,
            &overlay.state,
            &super::SnapshotCaptureControls(controls),
            super::arc_bytes::<ControlledCatalogSnapshot>,
            observer,
        )?;
        let owner = Arc::new(ControlledCatalogSnapshot {
            catalog: Self { state },
            memory,
        });
        controls.check_interruption()?;
        Ok(owner)
    }

    /// Compare logical record content, including removals and unchanged
    /// dependencies, rather than capacities or the global version counter.
    pub(crate) fn matches_database_transaction_metadata(
        &self,
        other: &Self,
        database: &str,
        check_shared_dependencies: bool,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        capture::matches_database_transaction_metadata(
            &self.state,
            &other.state,
            database,
            check_shared_dependencies,
            &super::SnapshotCaptureControls(controls),
            |_| {},
        )
    }

    pub(crate) fn matches_transaction_metadata(
        &self,
        other: &Self,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        self.matches_transaction_metadata_observer(other, controls, |_| {})
    }

    pub(super) fn matches_transaction_metadata_observer(
        &self,
        other: &Self,
        controls: &QueryExecutionControls,
        observer: impl FnMut(CaptureBoundary),
    ) -> Result<bool, CassieError> {
        capture::matches_transaction_metadata(
            &self.state,
            &other.state,
            &super::SnapshotCaptureControls(controls),
            observer,
        )
    }
}

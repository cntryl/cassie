//! Retained SQL catalog rows and their transaction-owned query-memory lease.

use std::alloc::Layout;
use std::fmt;
use std::sync::Arc;

use crate::app::CassieError;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use cassie_catalog::snapshot::{ExactMetadataEq, HeapBytes, SnapshotControls, SnapshotReservation};
use cassie_catalog::state::capture::{self, CaptureBoundary};

use super::Catalog;

mod database_scope;
mod ddl_rebase;
mod delta;
mod projection_staleness;
mod row_wait;

impl SnapshotControls for QueryExecutionControls {
    type Error = CassieError;
    type ExpressionAttachment = crate::sql::SubqueryOutcome;
    type Reservation = QueryMemoryReservation;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        QueryExecutionControls::check_interruption(self)
    }

    fn expression_clone_bytes(
        &self,
        expression: &cassie_sql::ast::Expr<Self::ExpressionAttachment>,
    ) -> Result<usize, Self::Error> {
        crate::sql::parse_analysis::expression_clone_bytes(expression, 0, self)
    }

    fn delta_map_allocation_error(&self, error: std::collections::TryReserveError) -> Self::Error {
        CassieError::ResourceLimit(format!("unable to allocate catalog delta map: {error}"))
    }

    fn reserve(&self, bytes: usize) -> Result<Self::Reservation, Self::Error> {
        self.reserve_query_memory(bytes)
    }

    fn snapshot_layout_overflow(&self) -> Self::Error {
        CassieError::ResourceLimit("catalog snapshot layout overflow".to_owned())
    }

    fn parse_name_parts(
        &self,
        raw: &str,
    ) -> Result<Option<cassie_core::catalog::controlled_name::Parts>, Self::Error> {
        crate::catalog::controlled_name::parse_parts(raw, self)
    }
}

impl SnapshotReservation for QueryMemoryReservation {
    type Error = CassieError;

    fn try_grow(&mut self, additional_bytes: usize) -> Result<(), Self::Error> {
        QueryMemoryReservation::try_grow(self, additional_bytes)
    }
}

pub(crate) struct ControlledCatalogSnapshot {
    catalog: Catalog,
    memory: QueryMemoryReservation,
}

impl ControlledCatalogSnapshot {
    pub(crate) const fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub(crate) const fn accounted_bytes(&self) -> usize {
        self.memory.bytes()
    }
}

impl fmt::Debug for ControlledCatalogSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ControlledCatalogSnapshot")
            .field("version", &self.catalog.version())
            .finish_non_exhaustive()
    }
}

impl Catalog {
    /// Creates a private catalog view for one explicit transaction.
    #[must_use]
    pub(crate) fn detached_transaction_snapshot(&self) -> Self {
        self.detached_transaction_snapshot_at(self.version())
    }

    pub(crate) fn detached_transaction_snapshot_at(&self, version: u64) -> Self {
        Self {
            state: self.state.detached_at(version),
        }
    }

    /// The caller holds the catalog publication write guard before entering its
    /// normal query-bound read scope. Names, descriptors and authorization remain
    /// live; this detached owner supplies the transaction's SQL catalog rows.
    pub(crate) fn snapshot_with_controls(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<Arc<ControlledCatalogSnapshot>, CassieError> {
        self.snapshot_with_observer(controls, |_| {})
    }

    fn snapshot_with_observer(
        &self,
        controls: &QueryExecutionControls,
        observer: impl FnMut(CaptureBoundary),
    ) -> Result<Arc<ControlledCatalogSnapshot>, CassieError> {
        let (state, memory) = capture::capture_snapshot(
            &self.state,
            controls,
            arc_bytes::<ControlledCatalogSnapshot>,
            observer,
        )?;
        let owner = Arc::new(ControlledCatalogSnapshot {
            catalog: Self { state },
            memory,
        });
        controls.check_interruption()?;
        Ok(owner)
    }
}

fn arc_bytes<T>() -> Result<usize, CassieError> {
    Layout::new::<[usize; 2]>()
        .extend(Layout::new::<T>())
        .map(|(layout, _)| layout.pad_to_align().size())
        .map_err(|_| CassieError::ResourceLimit("catalog snapshot layout overflow".to_owned()))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod delta_tests;

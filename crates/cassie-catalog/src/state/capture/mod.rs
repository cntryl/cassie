//! Consistent catalog captures: read-guard acquisition, charged cloning and metadata comparison.
//!
//! Lock acquisition order, observer boundaries, interruption checks and byte charges are part of
//! the capture contract. Each function here preserves that order exactly.

use std::alloc::Layout;

use crate::snapshot::SnapshotControls;
use crate::state::{CatalogMap, CatalogState};

mod database_scope;
mod delta;
mod guards;
mod rebase;
mod row_writes;
mod temporary_tables;

pub use delta::capture_delta_snapshot;
pub use rebase::can_rebase_table_publication;
pub use row_writes::can_rebase_over_row_writes;
pub use temporary_tables::can_rebase_temporary_tables;

use guards::CatalogReadGuards;

/// Points at which a snapshot capture or comparison yields to its observer.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CaptureBoundary {
    /// A catalog map lock is contended and the capture is about to retry.
    WaitingForLocks,
    /// Every map lock is held and the retained bytes have been charged.
    BeforeClone,
    /// One catalog map has been copied.
    MapCloned,
}

/// Captures a detached view of `state`, charging the owner allocation and retained maps.
///
/// `owner_bytes` is evaluated only after every map lock is held, so a failing owner layout is
/// reported at the same point as before.
///
/// # Errors
/// Returns the caller's interruption, accounting or memory-admission error.
#[doc(hidden)]
pub fn capture_snapshot<A, C>(
    state: &CatalogState<A>,
    controls: &C,
    owner_bytes: impl FnOnce() -> Result<usize, C::Error>,
    mut observer: impl FnMut(CaptureBoundary),
) -> Result<(CatalogState<A>, C::Reservation), C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    let guards = loop {
        controls.check_interruption()?;
        if let Some(guards) = CatalogReadGuards::try_from(state) {
            break guards;
        }
        // Never hold a subset while blocking on another map: existing
        // catalog writers can acquire multiple maps in different orders.
        observer(CaptureBoundary::WaitingForLocks);
        controls.check_interruption()?;
        std::thread::yield_now();
    };
    let bytes = guards.retained_bytes(controls, owner_bytes()?)?;
    let memory = controls.reserve(bytes)?;
    observer(CaptureBoundary::BeforeClone);
    controls.check_interruption()?;
    let catalog = guards.clone_catalog(
        state.detached_revisions_at(state.version()),
        controls,
        &mut observer,
    )?;
    Ok((catalog, memory))
}

/// Compares the transaction-owned maps of two catalog views for exact equality.
///
/// # Errors
/// Returns the caller's interruption or accounting error.
#[doc(hidden)]
pub fn matches_transaction_metadata<A, C>(
    initial: &CatalogState<A>,
    current: &CatalogState<A>,
    controls: &C,
    observer: impl FnMut(CaptureBoundary),
) -> Result<bool, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    compare_transaction_metadata(initial, current, controls, observer, |initial, current| {
        initial.matches_transaction_maps(current, controls)
    })
}

/// Compares the publication maps of one database, optionally including shared dependencies.
///
/// # Errors
/// Returns the caller's interruption or accounting error.
#[doc(hidden)]
pub fn matches_database_transaction_metadata<A, C>(
    initial: &CatalogState<A>,
    current: &CatalogState<A>,
    database: &str,
    check_shared_dependencies: bool,
    controls: &C,
    observer: impl FnMut(CaptureBoundary),
) -> Result<bool, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    compare_transaction_metadata(initial, current, controls, observer, |initial, current| {
        initial.matches_database_transaction_maps(
            current,
            database,
            check_shared_dependencies,
            controls,
        )
    })
}

fn compare_transaction_metadata<A, C>(
    initial: &CatalogState<A>,
    current: &CatalogState<A>,
    controls: &C,
    mut observer: impl FnMut(CaptureBoundary),
    compare: impl FnOnce(&CatalogReadGuards<'_, A>, &CatalogReadGuards<'_, A>) -> Result<bool, C::Error>,
) -> Result<bool, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    let (initial, current) = loop {
        controls.check_interruption()?;
        if let (Some(initial), Some(current)) = (
            CatalogReadGuards::try_from(initial),
            CatalogReadGuards::try_from(current),
        ) {
            break (initial, current);
        }
        observer(CaptureBoundary::WaitingForLocks);
        controls.check_interruption()?;
        std::thread::yield_now();
    };
    compare(&initial, &current)
}

fn arc_bytes<T, C: SnapshotControls>(controls: &C) -> Result<usize, C::Error> {
    Layout::new::<[usize; 2]>()
        .extend(Layout::new::<T>())
        .map(|(layout, _)| layout.pad_to_align().size())
        .map_err(|_| controls.snapshot_layout_overflow())
}

fn catalog_map_arc_bytes<T, C: SnapshotControls>(controls: &C) -> Result<usize, C::Error> {
    CatalogMap::<T>::retained_allocation_bytes().map_err(|_| controls.snapshot_layout_overflow())
}

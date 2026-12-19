//! Compose a detached catalog with only the transaction's own published-map changes.

use crate::snapshot::SnapshotControls;
use crate::state::CatalogState;

use super::{CaptureBoundary, CatalogReadGuards};

// This is the publication set of Catalog::publish_transaction_snapshot. All
// other maps inherit the supplied view, including live authorization metadata.
pub(super) fn is_transaction_map(name: &str) -> bool {
    matches!(
        name,
        "collections"
            | "namespaces"
            | "schemas"
            | "constraints"
            | "indexes"
            | "property_graphs"
            | "views"
            | "extensions"
            | "composite_types"
            | "domain_types"
            | "enum_types"
            | "sequences"
            | "rollups"
            | "retention_policies"
            | "vector_indexes"
            | "projections"
            | "cardinality"
            | "object_comments"
            | "role_object_grants"
    )
}

/// Captures `initial` with `base`'s and `overlay`'s transaction-owned maps composed over it.
///
/// `owner_bytes` is evaluated only after every map lock is held, so a failing owner layout is
/// reported at the same point as before.
///
/// # Errors
/// Returns the caller's interruption, accounting or memory-admission error.
#[doc(hidden)]
pub fn capture_delta_snapshot<A, C>(
    initial: &CatalogState<A>,
    base: &CatalogState<A>,
    overlay: &CatalogState<A>,
    controls: &C,
    owner_bytes: impl FnOnce() -> Result<usize, C::Error>,
    mut observer: impl FnMut(CaptureBoundary),
) -> Result<(CatalogState<A>, C::Reservation), C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    let (initial, base, staged) = loop {
        controls.check_interruption()?;
        if let (Some(initial), Some(base), Some(staged)) = (
            CatalogReadGuards::try_from(initial),
            CatalogReadGuards::try_from(base),
            CatalogReadGuards::try_from(overlay),
        ) {
            break (initial, base, staged);
        }
        observer(CaptureBoundary::WaitingForLocks);
        controls.check_interruption()?;
        std::thread::yield_now();
    };
    let bytes = initial.delta_retained_bytes(&base, &staged, controls, owner_bytes()?)?;
    let memory = controls.reserve(bytes)?;
    observer(CaptureBoundary::BeforeClone);
    controls.check_interruption()?;
    let catalog = initial.clone_catalog_delta(
        &base,
        &staged,
        overlay.detached_revisions_at(overlay.version()),
        controls,
        &mut observer,
    )?;
    Ok((catalog, memory))
}

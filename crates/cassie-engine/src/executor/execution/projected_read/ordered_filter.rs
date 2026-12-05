//! Exact residual predicates keep rejected heap rows out of ordered input.
use std::mem::size_of;
use std::time::Duration;

use super::{
    batch, filter, finish_projected_batches, projected_scan_pushdown_filter,
    record_projected_source_scan, scan, selected_scalar_index_for_plan, BatchRow,
    ExecutionBreakdownDurations, Instant, ProjectedFilteredReadSpec, ProjectedReadFinalization,
    QueryError,
};
use crate::catalog::collections::CollectionStorageMode;
use crate::midge::adapter::RowTraversal;
use crate::runtime::accounted::AccountedVec;
use crate::sql::ast::QuerySource;

pub(super) fn try_execute(
    finalization: ProjectedReadFinalization<'_>,
    spec: &ProjectedFilteredReadSpec,
    mut breakdown: Option<&mut ExecutionBreakdownDurations>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(expression) = &finalization.plan.filter else {
        return Ok(None);
    };
    let cassie = finalization.cassie;
    // Preserve legacy predicate pushdown, selected index paths, column tables
    // and alias qualification. This path uses only the plain RowStore cursor.
    if finalization.plan.order.is_empty()
        || !matches!(finalization.plan.source, QuerySource::Collection(_))
        || cassie.catalog.collection_storage_mode(&spec.collection)
            != Some(CollectionStorageMode::RowStore)
        || !scan::uses_controlled_row_scan(cassie, &spec.collection)
        || projected_scan_pushdown_filter(expression).is_some()
        || scan::has_covering_column_index(cassie, &spec.collection, &spec.scan_fields)
        || selected_scalar_index_for_plan(cassie, finalization.plan).is_some()
    {
        return Ok(None);
    }
    let started = breakdown.as_ref().map(|_| Instant::now());
    let Some(mut stream) = scan::projected_scan_stream_with_traversal(
        cassie,
        finalization.session,
        &spec.collection,
        &spec.scan_fields,
        None,
        RowTraversal::CompleteSource,
        finalization.controls,
    )?
    else {
        return Ok(None);
    };
    let predicate = filter::ControlledFilter::new(
        expression,
        finalization.params,
        None,
        finalization.user_functions,
        finalization.session,
        finalization.controls,
    );
    let mut survivors = AccountedVec::try_new(finalization.controls)?;
    let mut visited = 0_usize;
    let mut filter_elapsed = Duration::ZERO;
    while let Some(row) = stream.next_retained_row_with_lookup()? {
        visited = visited.saturating_add(1);
        let filter_started = started.map(|_| Instant::now());
        let matches = predicate.matches(&row)?;
        if let Some(filter_started) = filter_started {
            filter_elapsed += filter_started.elapsed();
        }
        if matches {
            // The row already owns its converted fields and lookup. Grow only
            // the survivor buffer. Rejected rows drop their lease immediately.
            survivors.try_push_with(0, || row)?;
        }
    }
    drop(stream);
    cassie.runtime.record_storage_access("data", false, true);
    record_projected_source_scan(cassie, spec, visited);
    if let (Some(breakdown), Some(started)) = (breakdown.as_deref_mut(), started) {
        // The cursor's scan time includes decoding. Exact WHERE work is separate.
        breakdown.scan += started.elapsed().saturating_sub(filter_elapsed);
        breakdown.filter += filter_elapsed;
    }

    let header = finalization
        .controls
        .reserve_query_memory(size_of::<batch::Batch>())?;
    let (rows, mut slots) = survivors.into_parts();
    let batches = vec![rows];
    slots.absorb(header);
    finish_projected_batches(finalization, batches, None, Some(slots), breakdown).map(Some)
}

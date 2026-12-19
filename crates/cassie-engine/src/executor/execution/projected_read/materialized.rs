//! Finish projected reads once their exact predicate has selected the input rows.
use super::{
    batch, heap_top_k_collection, projection, record_covering_index_usage, slice_batches_for_plan,
    sort_projected_batches, BatchRow, ExecutionBreakdownDurations, Instant,
    ProjectedReadFinalization, QueryError,
};
use crate::executor::execution::dispatch::estimate_batch_bytes;
use crate::executor::execution::projection_handoff::ProjectionOutputMemory;
use cassie_runtime::controls::QueryMemoryReservation;

pub(super) fn finish_projected_batches(
    finalization: ProjectedReadFinalization<'_>,
    batches: Vec<batch::Batch>,
    batch_memory: Option<QueryMemoryReservation>,
    input_slots: Option<QueryMemoryReservation>,
    breakdown: Option<&mut ExecutionBreakdownDurations>,
) -> Result<Vec<BatchRow>, QueryError> {
    finish_projected(
        finalization,
        batches,
        batch_memory,
        input_slots,
        breakdown,
        false,
    )
}

pub(in crate::executor::execution) fn finish_projected_top_k(
    finalization: ProjectedReadFinalization<'_>,
    batches: Vec<batch::Batch>,
    input_slots: QueryMemoryReservation,
    breakdown: Option<&mut ExecutionBreakdownDurations>,
) -> Result<Vec<BatchRow>, QueryError> {
    finish_projected(
        finalization,
        batches,
        None,
        Some(input_slots),
        breakdown,
        true,
    )
}

fn finish_projected(
    finalization: ProjectedReadFinalization<'_>,
    batches: Vec<batch::Batch>,
    // Streamed rows own their bodies individually. Materialized legacy rows
    // instead keep the caller's temporary body reservation here.
    mut batch_memory: Option<QueryMemoryReservation>,
    mut input_slots: Option<QueryMemoryReservation>,
    mut breakdown: Option<&mut ExecutionBreakdownDurations>,
    streaming_top_k: bool,
) -> Result<Vec<BatchRow>, QueryError> {
    // Drop the owned backing before the argument reservations if preadmission
    // fails while these batches are still live.
    let mut batches = batches;
    let mut heap_top_k_collection_name = None;
    if streaming_top_k {
        heap_top_k_collection_name = heap_top_k_collection(finalization.plan);
    } else if finalization.apply_sort && !finalization.plan.order.is_empty() {
        let started = breakdown.as_ref().map(|_| Instant::now());
        (batches, heap_top_k_collection_name) = sort_projected_batches(
            batches,
            finalization.plan,
            finalization.params,
            finalization.user_functions,
            finalization.session,
            finalization.controls,
        )?;
        drop(input_slots.take());
        if let Some(memory) = &mut batch_memory {
            // Sorting moves the same rows, and top-k can discard some of them.
            memory.shrink_to(estimate_batch_bytes(&batches));
        }
        if let (Some(breakdown), Some(started)) = (breakdown.as_deref_mut(), started) {
            breakdown.sort += started.elapsed();
        }
    }

    let started = breakdown.as_ref().map(|_| Instant::now());
    let (projected_output_memory, projection_slice_memory) = if streaming_top_k {
        ProjectionOutputMemory::admit_retained_copy(
            finalization.controls,
            &batches,
            &finalization.plan.projection,
        )?
    } else {
        ProjectionOutputMemory::admit(
            finalization.controls,
            &batches,
            &finalization.plan.projection,
            true,
            false,
        )?
    };
    let mut projected_batches = projection::project_batches(
        batches,
        &finalization.plan.projection,
        finalization.params,
        None,
        finalization.user_functions,
        finalization.session,
    )?;
    drop(input_slots);
    drop(batch_memory);
    let projected_output_memory =
        projected_output_memory.retain(finalization.controls, &mut projected_batches)?;
    if let (Some(breakdown), Some(started)) = (breakdown.as_deref_mut(), started) {
        breakdown.projection += started.elapsed();
    }

    let started = breakdown.as_ref().map(|_| Instant::now());
    let batches = slice_batches_for_plan(
        projected_batches,
        finalization.plan.offset_value(),
        finalization.plan.limit_value(),
    );
    let rows = batch::try_flatten_batches(batches)?;
    drop(projected_output_memory);
    drop(projection_slice_memory);
    if let (Some(breakdown), Some(started)) = (breakdown, started) {
        breakdown.result_build += started.elapsed();
    }
    if let Some(collection) = heap_top_k_collection_name {
        finalization
            .cassie
            .runtime
            .record_read_path_heap_top_k(&collection, rows.len());
    }
    record_covering_index_usage(
        finalization.cassie,
        finalization.plan,
        rows.len(),
        finalization.index_usage,
    );

    Ok(rows)
}

//! Finish projected reads once their exact predicate has selected the input rows.
use super::{
    batch, heap_top_k_collection, projection, record_covering_index_usage, slice_batches_for_plan,
    sort_projected_batches, BatchRow, ExecutionBreakdownDurations, Instant,
    ProjectedReadFinalization, QueryError,
};
use crate::executor::execution::dispatch::settle_batches;
use crate::executor::execution::projection_handoff::ProjectionOutputMemory;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::mul;
use std::mem::size_of;

pub(super) fn finish_projected_batches(
    finalization: ProjectedReadFinalization<'_>,
    batches: Vec<batch::Batch>,
    breakdown: Option<&mut ExecutionBreakdownDurations>,
) -> Result<Vec<BatchRow>, QueryError> {
    finish_projected(finalization, batches, breakdown, false)
}

/// `input_slots` pays for the rows' directory, which the rows take over.
pub(in crate::executor::execution) fn finish_projected_top_k(
    finalization: ProjectedReadFinalization<'_>,
    mut batches: Vec<batch::Batch>,
    input_slots: QueryMemoryReservation,
    breakdown: Option<&mut ExecutionBreakdownDurations>,
) -> Result<Vec<BatchRow>, QueryError> {
    batch::settle(finalization.controls, &mut batches, Some(input_slots))?;
    finish_projected(finalization, batches, breakdown, true)
}

/// `batches` hold exactly the memory they are charged for.
fn finish_projected(
    finalization: ProjectedReadFinalization<'_>,
    mut batches: Vec<batch::Batch>,
    mut breakdown: Option<&mut ExecutionBreakdownDurations>,
    streaming_top_k: bool,
) -> Result<Vec<BatchRow>, QueryError> {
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
        if let (Some(breakdown), Some(started)) = (breakdown.as_deref_mut(), started) {
            breakdown.sort += started.elapsed();
        }
    }

    let started = breakdown.as_ref().map(|_| Instant::now());
    let mut output_memory = ProjectionOutputMemory::admit(
        finalization.controls,
        finalization.session,
        &batches,
        &finalization.plan.projection,
    )?;
    let mut projected_batches =
        output_memory.project(finalization.controls, batches, |batches, charge| {
            projection::project_batches_charging(
                batches,
                &finalization.plan.projection,
                &crate::executor::filter::evaluation::ProjectionValueContext {
                    params: finalization.params,
                    search: None,
                    functions: finalization.user_functions,
                    session: finalization.session,
                    resolver: None,
                },
                charge,
            )
        })?;
    output_memory.settle(finalization.controls, &mut projected_batches)?;
    if let (Some(breakdown), Some(started)) = (breakdown.as_deref_mut(), started) {
        breakdown.projection += started.elapsed();
    }

    let started = breakdown.as_ref().map(|_| Instant::now());
    let projected_rows = projected_batches.iter().map(Vec::len).sum::<usize>();
    // Slicing and flattening each build a directory beside the one they drain.
    let directory = finalization
        .controls
        .reserve_query_memory(mul(projected_rows, size_of::<BatchRow>())?)?;
    let mut batches = slice_batches_for_plan(
        projected_batches,
        finalization.plan.offset_value(),
        finalization.plan.limit_value(),
    );
    if batches.iter().map(Vec::len).sum::<usize>() < projected_rows {
        settle_batches(finalization.controls, &mut batches)?;
    }
    let rows = batch::flatten_batches(batches);
    drop(directory);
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

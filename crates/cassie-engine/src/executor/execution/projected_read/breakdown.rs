use super::{
    batch, ensure_query_memory_budget, execute_projected_point_lookup_read,
    filter_projected_batches, point_lookup_read_spec, projected_filtered_read_spec, projection,
    record_covering_index_usage, scan_projected_read_batches, slice_batches_for_plan,
    sort_projected_batches, virtual_views, BatchRow, Cassie, CassieSession,
    ExecutionBreakdownDurations, FunctionMeta, HashMap, Instant, LogicalPlan,
    ProjectedReadFinalization, QueryError, QueryExecutionControls, Value,
};
use crate::executor::execution::time_series_read;

pub(in crate::executor::execution) fn execute_projected_filtered_read_with_breakdown(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<(Vec<BatchRow>, ExecutionBreakdownDurations)>, QueryError> {
    let Some(spec) = projected_filtered_read_spec(plan) else {
        return super::typed::try_execute(cassie, session, plan, user_functions, params, controls);
    };
    if virtual_views::schema(&spec.collection).is_some()
        || cassie.catalog.get_view(&spec.collection).is_some()
    {
        return Ok(None);
    }
    if let Some(rows) = time_series_read::try_execute_time_series_read(
        cassie,
        session,
        plan,
        user_functions,
        params,
        controls,
    )? {
        return Ok(Some((rows, ExecutionBreakdownDurations::default())));
    }

    let mut breakdown = ExecutionBreakdownDurations::default();

    if let Some(result) = point_lookup(cassie, session, plan, user_functions, params, controls)? {
        return Ok(Some(result));
    }

    if let Some(result) =
        super::typed::try_execute(cassie, session, plan, user_functions, params, controls)?
    {
        return Ok(Some(result));
    }

    let scan = scan_projected_read_batches(cassie, session, &spec, plan, controls)?;
    let mut batches = scan.batches;
    let mut batch_memory = ensure_query_memory_budget(controls, &batches)?;
    record_scan_durations(&mut breakdown, &scan.scan_timings, scan.started);

    let mut filter_slots = None;
    if let Some(filter_expr) = plan.filter.as_ref().filter(|_| scan.pushdown_filter_absent) {
        let filter_started = Instant::now();
        let (filtered_batches, slots) = filter_projected_batches(
            ProjectedReadFinalization {
                cassie,
                session,
                plan,
                user_functions,
                params,
                controls,
                apply_filter: true,
                apply_sort: true,
                index_usage: None,
            },
            batches,
            filter_expr,
        )?;
        batches = filtered_batches;
        filter_slots = Some(slots);
        batch_memory.shrink_to(super::super::dispatch::estimate_batch_bytes(&batches));
        breakdown.filter += filter_started.elapsed();
    }

    let mut heap_top_k_collection_name = None;
    if !plan.order.is_empty() {
        let sort_started = Instant::now();
        (batches, heap_top_k_collection_name) =
            sort_projected_batches(batches, plan, params, user_functions, session, controls)?;
        drop(filter_slots.take());
        batch_memory.shrink_to(super::super::dispatch::estimate_batch_bytes(&batches));
        breakdown.sort += sort_started.elapsed();
    }

    let projection_started = Instant::now();
    let (projected_output_memory, projection_slice_memory) =
        super::super::projection_handoff::ProjectionOutputMemory::admit(
            controls,
            &batches,
            &plan.projection,
            true,
            false,
        )?;
    let mut projected_batches = projection::project_batches(
        batches,
        &plan.projection,
        params,
        None,
        user_functions,
        session,
    )?;
    drop(filter_slots);
    drop(batch_memory);
    let projected_output_memory =
        projected_output_memory.retain(controls, &mut projected_batches)?;
    breakdown.projection += projection_started.elapsed();

    let result_started = Instant::now();
    let batches =
        slice_batches_for_plan(projected_batches, plan.offset_value(), plan.limit_value());
    let rows = batch::try_flatten_batches(batches)?;
    drop(projected_output_memory);
    drop(projection_slice_memory);
    breakdown.result_build += result_started.elapsed();

    record_breakdown_read_path(cassie, plan, heap_top_k_collection_name, rows.len());

    Ok(Some((rows, breakdown)))
}

fn record_scan_durations(
    breakdown: &mut ExecutionBreakdownDurations,
    timings: &super::scan::ScanTimings,
    started: Instant,
) {
    breakdown.row_decode += timings.row_decode;
    let measured_scan = timings.scan.saturating_add(timings.row_decode);
    breakdown.scan += timings
        .scan
        .saturating_add(started.elapsed().saturating_sub(measured_scan));
}

fn point_lookup(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<(Vec<BatchRow>, ExecutionBreakdownDurations)>, QueryError> {
    let Some(spec) = point_lookup_read_spec(plan, params) else {
        return Ok(None);
    };
    let started = Instant::now();
    let rows = execute_projected_point_lookup_read(
        cassie,
        session,
        user_functions,
        params,
        controls,
        plan,
        &spec,
    )?;
    Ok(Some((
        rows,
        ExecutionBreakdownDurations {
            result_build: started.elapsed(),
            ..ExecutionBreakdownDurations::default()
        },
    )))
}

fn record_breakdown_read_path(
    cassie: &Cassie,
    plan: &LogicalPlan,
    heap_top_k_collection_name: Option<String>,
    row_count: usize,
) {
    if let Some(collection) = heap_top_k_collection_name {
        cassie
            .runtime
            .record_read_path_heap_top_k(&collection, row_count);
    }
    record_covering_index_usage(cassie, plan, row_count, None);
}

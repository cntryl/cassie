use super::{
    ensure_query_memory_budget, execute_projected_point_lookup_read, filter_projected_batches,
    finish_projected_batches, ordered_filter, point_lookup_read_spec, projected_filtered_read_spec,
    scan_projected_read_batches, virtual_views, BatchRow, Cassie, CassieSession,
    ExecutionBreakdownDurations, FunctionMeta, HashMap, Instant, LogicalPlan,
    ProjectedReadFinalization, QueryError, Value,
};
use crate::executor::execution::time_series_read;
use cassie_runtime::controls::QueryExecutionControls;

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

    let finalization = ProjectedReadFinalization {
        cassie,
        session,
        plan,
        user_functions,
        params,
        controls,
        apply_filter: true,
        apply_sort: true,
        index_usage: None,
    };
    if let Some(rows) = ordered_filter::try_execute(finalization, &spec, Some(&mut breakdown))? {
        return Ok(Some((rows, breakdown)));
    }

    let scan = scan_projected_read_batches(cassie, session, &spec, plan, params, controls)?;
    let mut batches = scan.batches;
    let mut batch_memory = ensure_query_memory_budget(controls, &batches)?;
    record_scan_durations(&mut breakdown, &scan.scan_timings, scan.started);

    let mut filter_slots = None;
    if let Some(filter_expr) = plan.filter.as_ref().filter(|_| scan.pushdown_filter_absent) {
        let filter_started = Instant::now();
        let (filtered_batches, slots) =
            filter_projected_batches(finalization, batches, filter_expr)?;
        batches = filtered_batches;
        filter_slots = Some(slots);
        batch_memory.shrink_to(super::super::dispatch::estimate_batch_bytes(&batches));
        breakdown.filter += filter_started.elapsed();
    }

    let rows = finish_projected_batches(
        finalization,
        batches,
        Some(batch_memory),
        filter_slots,
        Some(&mut breakdown),
    )?;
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

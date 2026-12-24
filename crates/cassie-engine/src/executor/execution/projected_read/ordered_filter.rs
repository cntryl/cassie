//! Evaluate exact predicates before retaining rows for projected ordering.
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::time::Duration;

use super::{
    batch, filter, finish_projected_batches, materialized::finish_projected_top_k,
    projected_scan_limit, projected_scan_pushdown_filter, record_projected_source_scan, scan,
    selected_scalar_index_for_plan, sort, BatchRow, Cassie, ExecutionBreakdownDurations, Instant,
    LogicalPlan, ProjectedFilteredReadSpec, ProjectedReadFinalization, QueryError,
};
use crate::sql::ast::{Expr, QuerySource, SelectItem};
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_storage::adapter::RowTraversal;

mod survivors;
use survivors::OrderedSurvivors;

pub(super) fn try_execute(
    finalization: ProjectedReadFinalization<'_>,
    spec: &ProjectedFilteredReadSpec,
    mut breakdown: Option<&mut ExecutionBreakdownDurations>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let plan = finalization.plan;
    let cassie = finalization.cassie;
    if !reads_ordered_rows(cassie, plan, spec) {
        return Ok(None);
    }
    let window = streaming_window(finalization, spec);
    if plan.filter.is_none() && window.is_none() {
        return Ok(None);
    }
    let column_index = scan::column_index_use(cassie, &spec.collection, &spec.scan_fields)?;
    if matches!(column_index, scan::ColumnIndexUse::Current) {
        return Ok(None);
    }

    let started = breakdown.as_ref().map(|_| Instant::now());
    let source_rows = finalization.rows_to_read(RowTraversal::CompleteSource)?;
    let Some(stream) = scan::projected_scan_stream_with_traversal(
        cassie,
        finalization.session,
        &spec.collection,
        &spec.scan_fields,
        None,
        source_rows.traversal(),
        finalization.controls,
    )?
    else {
        return Ok(None);
    };
    let predicate = plan.filter.as_ref().map(|expression| {
        filter::ControlledFilter::new(
            expression,
            finalization.params,
            None,
            finalization.user_functions,
            finalization.session,
            finalization.controls,
        )
    });
    let mut selection = if let Some(window) = window {
        let eval = sort::EvalInput {
            order: &plan.order,
            projection: &plan.projection,
            params: finalization.params,
            search_context: None,
            user_functions: finalization.user_functions,
            session: finalization.session,
        };
        OrderedSelection::TopK(sort::StreamingTopK::new(
            window,
            eval,
            finalization.controls,
        )?)
    } else {
        OrderedSelection::All(OrderedSurvivors::new(finalization.controls)?)
    };

    let (visited, filter_elapsed, sort_elapsed) = scan_selection(
        stream,
        predicate.as_ref(),
        &mut selection,
        started.is_some(),
    )?;
    cassie
        .runtime
        .record_statement_storage_access(finalization.controls, "data", false, true);
    if let scan::ColumnIndexUse::Unused(reason) = column_index {
        cassie.runtime.record_column_batch_fallback(reason.as_str());
    }
    record_projected_source_scan(cassie, spec, &source_rows, visited);
    if let (Some(breakdown), Some(started)) = (breakdown.as_deref_mut(), started) {
        breakdown.scan += started
            .elapsed()
            .saturating_sub(filter_elapsed.saturating_add(sort_elapsed));
        breakdown.filter += filter_elapsed;
    }

    let header = finalization
        .controls
        .reserve_query_memory(size_of::<batch::Batch>())?;
    let sort_finished = started.filter(|_| window.is_some()).map(|_| Instant::now());
    let (rows, mut slots) = selection.into_rows()?;
    let mut batches = vec![rows];
    slots.absorb(header);
    if window.is_some() {
        if let (Some(breakdown), Some(sort_finished)) = (&mut breakdown, sort_finished) {
            breakdown.sort += sort_elapsed.saturating_add(sort_finished.elapsed());
        }
        finish_projected_top_k(finalization, batches, slots, breakdown).map(Some)
    } else {
        batch::settle(finalization.controls, &mut batches, Some(slots))?;
        finish_projected_batches(finalization, batches, breakdown).map(Some)
    }
}

/// Preserves legacy predicate pushdown, selected index paths, column tables and
/// alias qualification. This path reads the stored rows, which a table with a
/// column index has too.
fn reads_ordered_rows(
    cassie: &Cassie,
    plan: &LogicalPlan,
    spec: &ProjectedFilteredReadSpec,
) -> bool {
    let column_type = |field: &str| cassie.catalog.field_type(&spec.collection, field);
    !plan.order.is_empty()
        && matches!(plan.source, QuerySource::Collection(_))
        && cassie
            .catalog
            .collection_storage_mode(&spec.collection)
            .is_some_and(|mode| !mode.uses_column_store_storage())
        && scan::uses_controlled_row_scan(cassie, &spec.collection)
        && plan.filter.as_ref().is_none_or(|expression| {
            projected_scan_pushdown_filter(expression, &column_type).is_none()
        })
        && selected_scalar_index_for_plan(cassie, plan).is_none()
}

fn scan_selection(
    mut stream: scan::ProjectedScanStream<'_>,
    predicate: Option<&filter::ControlledFilter<'_>>,
    selection: &mut OrderedSelection<'_>,
    profile: bool,
) -> Result<(usize, Duration, Duration), QueryError> {
    let mut visited = 0_usize;
    let mut filter_elapsed = Duration::ZERO;
    let mut sort_elapsed = Duration::ZERO;
    while let Some(row) = stream.next_retained_row_with_lookup()? {
        visited = visited.saturating_add(1);
        if let Some(predicate) = predicate {
            let filter_started = profile.then(Instant::now);
            let matches = predicate.matches(&row)?;
            if let Some(filter_started) = filter_started {
                filter_elapsed += filter_started.elapsed();
            }
            if !matches {
                continue;
            }
        }
        match selection {
            OrderedSelection::TopK(top) => {
                let sort_started = profile.then(Instant::now);
                top.push(row)?;
                if let Some(sort_started) = sort_started {
                    sort_elapsed += sort_started.elapsed();
                }
            }
            OrderedSelection::All(rows) => {
                // The converted row already owns its fields and lookup.
                rows.try_push(row)?;
            }
        }
    }

    Ok((visited, filter_elapsed, sort_elapsed))
}

fn streaming_window(
    finalization: ProjectedReadFinalization<'_>,
    spec: &ProjectedFilteredReadSpec,
) -> Option<NonZeroUsize> {
    let plan = finalization.plan;
    if plan.limit_value().is_none_or(|limit| limit <= 0)
        || (plan.filter.is_none() && plan.order.len() == 1)
        || finalization.controls.uses_relational_cte_boundary()
        || plan
            .projection
            .iter()
            .any(|item| !matches!(item, SelectItem::Column { alias: None, .. }))
    {
        return None;
    }
    let window = projected_scan_limit(plan.limit_value(), plan.offset_value())
        .and_then(NonZeroUsize::new)?;
    let supported =
        finalization
            .cassie
            .catalog
            .inspect_collection_schema(&spec.collection, |schema| {
                plan.order.iter().all(|item| {
                    let Expr::Column(name) = &item.expr else {
                        return false;
                    };
                    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
                        && matches!(
                            scan::field_data_type(Some(schema), name),
                            Some(DataType::BigInt | DataType::Boolean)
                        )
                })
            })?;
    supported.then_some(window)
}

enum OrderedSelection<'a> {
    All(OrderedSurvivors),
    TopK(sort::StreamingTopK<'a>),
}

impl OrderedSelection<'_> {
    fn into_rows(self) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
        match self {
            Self::All(rows) => Ok(rows.into_parts()),
            Self::TopK(top) => top.into_rows(),
        }
    }
}

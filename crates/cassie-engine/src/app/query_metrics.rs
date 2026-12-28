use super::query_explain::{
    QueryPlanAnalyze, QueryPlanAnalyzeDiagnostics, QueryPlanOperatorActual,
    QueryPlanOrderedJoinWork,
};
use crate::app::RuntimeFeedbackObservation;
use cassie_runtime::controls::StatementReadCounts;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

pub(crate) struct RuntimeFeedbackDeltas {
    pub(crate) storage_reads: u64,
    pub(crate) storage_writes: u64,
    pub(crate) temp_writes: u64,
    pub(crate) candidate_count: u64,
    pub(crate) result_count: u64,
    /// The statement spilled its own output to temporary storage.
    pub(crate) spilled: bool,
    /// The statement's own memory budget refused a reservation.
    pub(crate) memory_pressure: bool,
}

/// One statement's own work between two readings of its controls.
///
/// Feedback describes the statement that ran, so it reads the statement's own
/// counters, shared by its workers and captured reads, rather than subtracting
/// process-wide totals that other sessions move at the same time.
pub(crate) struct StatementWindow {
    work: crate::runtime::StatementWorkCounts,
    refusals: usize,
}

impl StatementWindow {
    pub(crate) fn open(controls: &cassie_runtime::controls::QueryExecutionControls) -> Self {
        Self {
            work: controls.statement_work().counts(),
            refusals: controls.request_memory().budget_refusal_revision(),
        }
    }

    /// The work done since `open`. `spilled` is whether the statement took its
    /// spill path; only the caller that chose the path knows.
    pub(crate) fn close(
        &self,
        controls: &cassie_runtime::controls::QueryExecutionControls,
        spilled: bool,
    ) -> RuntimeFeedbackDeltas {
        let work = controls.statement_work().counts().since(self.work);
        RuntimeFeedbackDeltas {
            storage_reads: work.data_reads,
            storage_writes: work.data_writes,
            temp_writes: work.temp_writes,
            candidate_count: work.candidates,
            result_count: work.results,
            spilled,
            memory_pressure: controls.request_memory().budget_refusal_revision() != self.refusals,
        }
    }
}

impl RuntimeFeedbackDeltas {
    pub(crate) fn to_observation(
        &self,
        execution: Result<usize, &CassieError>,
        elapsed_ms: u64,
    ) -> RuntimeFeedbackObservation {
        RuntimeFeedbackObservation {
            rows_in: self
                .storage_reads
                .saturating_add(self.candidate_count)
                .max(execution.unwrap_or(0) as u64),
            rows_out: execution.unwrap_or(0) as u64,
            elapsed_ms,
            storage_reads: self.storage_reads,
            storage_writes: self.storage_writes,
            temp_writes: self.temp_writes,
            candidate_count: self.candidate_count,
            result_count: self.result_count,
            error_class: execution
                .err()
                .map(|error| cassie_runtime::error_class(error).to_string()),
            spilled: self.spilled,
            memory_pressure: self.memory_pressure,
        }
    }
}

pub(crate) struct ExplainAnalyzeReport {
    pub(crate) ordered_join: Option<cassie_runtime::statement::OrderedJoinCounts>,
    pub(crate) scalar_join: Option<cassie_runtime::statement::ScalarJoinWork>,
    pub(crate) result: QueryResult,
    pub(crate) elapsed_ms: u128,
    pub(crate) statement_peak_accounted_memory_bytes: usize,
    pub(crate) deltas: ExplainAnalyzeDeltas,
    /// Runtime-wide column vector reader work during the execution window.
    pub(crate) vector: cassie_storage::adapter::ColumnVectorReadSnapshot,
    pub(crate) column_vector_top_k: bool,
    pub(crate) reads: StatementReadCounts,
}

const STATEMENT_TIME_SCOPE: &str = "statement";
const RUNTIME_WINDOW_SCOPE: &str = "runtime_window";
const ORDERED_JOIN_OPERATOR: &str = "ordered_index_nested_loop";

impl ExplainAnalyzeReport {
    fn operator_actual_counts_scope(&self) -> &'static str {
        if self.ordered_join.is_some() {
            "ordered_join_legacy_mapping"
        } else {
            "plan_estimate_and_statement"
        }
    }

    fn observed_operator_work(&self) -> Option<QueryPlanOrderedJoinWork> {
        self.ordered_join.map(|counts| QueryPlanOrderedJoinWork {
            operator: ORDERED_JOIN_OPERATOR,
            order_index_entries: counts.order_index_entries,
            order_rows: counts.order_rows,
            dimension_probes: counts.dimension_probes,
            dimension_base_fetches: counts.dimension_base_fetches,
            intermediate_rows: counts.intermediate_rows,
            fully_joined_rows: counts.fully_joined_rows,
            joined_rows: counts.joined_rows,
        })
    }
}

pub(crate) struct ExplainAnalyzeDeltas {
    pub(crate) runtime: RuntimeFeedbackDeltas,
    pub(crate) graph: GraphReadDeltas,
    pub(crate) plan_cache_hits: u64,
    pub(crate) plan_cache_misses: u64,
    pub(crate) parallel_aggregations: u64,
    pub(crate) parallel_aggregation_fallbacks: u64,
    pub(crate) parallel_aggregation_workers: u64,
    pub(crate) parallel_aggregation_groups: u64,
    pub(crate) adaptive_plan_decisions: u64,
    pub(crate) adaptive_plan_selected: u64,
    pub(crate) operator_switch_attempts: u64,
    pub(crate) operator_switch_successes: u64,
    pub(crate) operator_switch_skips: u64,
    pub(crate) operator_switch_fallbacks: u64,
}

/// Runtime-wide graph read changes during the analyzed execution.
pub(crate) struct GraphReadDeltas {
    pub(crate) index_entries: u64,
    pub(crate) row_fetches: u64,
    pub(crate) full_rows: u64,
    pub(crate) overlay_changes: u64,
    pub(crate) cache_hits: u64,
    pub(crate) validation_rows: u64,
    pub(crate) frontier_peak: u64,
    pub(crate) edges_admitted: u64,
    pub(crate) neighborhoods: u64,
}

impl GraphReadDeltas {
    fn from_snapshots(
        before: &crate::runtime::RuntimeMetricsSnapshot,
        after: &crate::runtime::RuntimeMetricsSnapshot,
    ) -> Self {
        let (before, after) = (&before.read_paths, &after.read_paths);
        Self {
            index_entries: after
                .graph_index_entries
                .saturating_sub(before.graph_index_entries),
            row_fetches: after
                .graph_row_fetches
                .saturating_sub(before.graph_row_fetches),
            full_rows: after.graph_full_rows.saturating_sub(before.graph_full_rows),
            overlay_changes: after
                .graph_overlay_changes
                .saturating_sub(before.graph_overlay_changes),
            cache_hits: after
                .graph_cache_hits
                .saturating_sub(before.graph_cache_hits),
            validation_rows: after
                .graph_validation_rows
                .saturating_sub(before.graph_validation_rows),
            frontier_peak: after.graph_last_frontier_peak,
            edges_admitted: after
                .graph_edges_admitted
                .saturating_sub(before.graph_edges_admitted),
            neighborhoods: after
                .graph_neighborhoods_expanded
                .saturating_sub(before.graph_neighborhoods_expanded),
        }
    }

    /// The `graph_reads=` payload of the analyzed plan text.
    pub(crate) fn text(&self) -> String {
        format!(
            "index_entries:{},row_fetches:{},full_rows:{},overlay_changes:{},cache_hits:{},validation_rows:{},frontier_peak:{},edges_admitted:{},neighborhoods:{}",
            self.index_entries,
            self.row_fetches,
            self.full_rows,
            self.overlay_changes,
            self.cache_hits,
            self.validation_rows,
            self.frontier_peak,
            self.edges_admitted,
            self.neighborhoods
        )
    }
}

impl ExplainAnalyzeDeltas {
    /// `runtime` is the statement's own work; the other deltas are
    /// engine-wide counters EXPLAIN reports around the statement.
    pub(crate) fn from_snapshots(
        before: &crate::runtime::RuntimeMetricsSnapshot,
        after: &crate::runtime::RuntimeMetricsSnapshot,
        runtime: RuntimeFeedbackDeltas,
    ) -> Self {
        Self {
            runtime,
            graph: GraphReadDeltas::from_snapshots(before, after),
            plan_cache_hits: after.plan_cache.hits.saturating_sub(before.plan_cache.hits),
            plan_cache_misses: after
                .plan_cache
                .misses
                .saturating_sub(before.plan_cache.misses),
            parallel_aggregations: after
                .parallel_aggregation
                .aggregations
                .saturating_sub(before.parallel_aggregation.aggregations),
            parallel_aggregation_fallbacks: after
                .parallel_aggregation
                .fallback_aggregations
                .saturating_sub(before.parallel_aggregation.fallback_aggregations),
            parallel_aggregation_workers: after
                .parallel_aggregation
                .workers
                .saturating_sub(before.parallel_aggregation.workers),
            parallel_aggregation_groups: after
                .parallel_aggregation
                .groups
                .saturating_sub(before.parallel_aggregation.groups),
            adaptive_plan_decisions: after
                .adaptive_candidates
                .plan_decisions
                .saturating_sub(before.adaptive_candidates.plan_decisions),
            adaptive_plan_selected: after
                .adaptive_candidates
                .plan_selected_alternatives
                .saturating_sub(before.adaptive_candidates.plan_selected_alternatives),
            operator_switch_attempts: after
                .adaptive_candidates
                .operator_switch_attempts
                .saturating_sub(before.adaptive_candidates.operator_switch_attempts),
            operator_switch_successes: after
                .adaptive_candidates
                .operator_switch_successes
                .saturating_sub(before.adaptive_candidates.operator_switch_successes),
            operator_switch_skips: after
                .adaptive_candidates
                .operator_switch_skips
                .saturating_sub(before.adaptive_candidates.operator_switch_skips),
            operator_switch_fallbacks: after
                .adaptive_candidates
                .operator_switch_fallbacks
                .saturating_sub(before.adaptive_candidates.operator_switch_fallbacks),
        }
    }

    pub(crate) fn to_success_observation(
        &self,
        result: &QueryResult,
        elapsed_ms: u64,
    ) -> RuntimeFeedbackObservation {
        RuntimeFeedbackObservation {
            rows_in: self
                .runtime
                .storage_reads
                .saturating_add(self.runtime.candidate_count)
                .max(result.row_count() as u64),
            rows_out: result.row_count() as u64,
            elapsed_ms,
            storage_reads: self.runtime.storage_reads,
            storage_writes: self.runtime.storage_writes,
            temp_writes: self.runtime.temp_writes,
            candidate_count: self.runtime.candidate_count,
            result_count: self.runtime.result_count,
            error_class: None,
            spilled: self.runtime.spilled,
            memory_pressure: self.runtime.memory_pressure,
        }
    }
}

pub(crate) fn append_explain_analyze(
    plan: &mut super::query_explain::PlanText,
    physical: &crate::planner::physical::PhysicalPlan,
    report: &ExplainAnalyzeReport,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), cassie_runtime::CassieError> {
    plan.try_append(controls, |allocation| {
    let actual_operators = actual_operator_diagnostics(physical, report, allocation)?;
    let deltas = &report.deltas;
    let runtime = &deltas.runtime;
    allocation.format(format_args!(
        " analyze=true actual_rows={} actual_ms={} operator_actuals={} diagnostics=plan_cache_hits_delta:{},plan_cache_misses_delta:{},storage_reads_delta:{},storage_writes_delta:{},temp_writes_delta:{},candidate_count_delta:{},result_count_delta:{},parallel_aggregations_delta:{},parallel_aggregation_fallback_delta:{},parallel_aggregation_workers_delta:{},parallel_aggregation_groups_delta:{},adaptive_plan_decisions_delta:{},adaptive_plan_selected_delta:{},operator_switch_attempts_delta:{},operator_switch_success_delta:{},operator_switch_skips_delta:{},operator_switch_fallbacks_delta:{} actual_column_vector_top_k={}",
        report.result.row_count(),
        report.elapsed_ms,
        actual_operators,
        deltas.plan_cache_hits,
        deltas.plan_cache_misses,
        runtime.storage_reads,
        runtime.storage_writes,
        runtime.temp_writes,
        runtime.candidate_count,
        runtime.result_count,
        deltas.parallel_aggregations,
        deltas.parallel_aggregation_fallbacks,
        deltas.parallel_aggregation_workers,
        deltas.parallel_aggregation_groups,
        deltas.adaptive_plan_decisions,
        deltas.adaptive_plan_selected,
        deltas.operator_switch_attempts,
        deltas.operator_switch_successes,
        deltas.operator_switch_skips,
        deltas.operator_switch_fallbacks,
        report.column_vector_top_k
    ))
    })?;
    plan.try_append(controls, |allocation| {
        allocation.format(format_args!(
            " column_vector_batches_delta={} column_vector_lanes_delta={} column_vector_values_delta={} column_vector_staged_rows_delta={} column_vector_segments_pruned_delta={} column_vector_partitions_delta={} column_vector_workers_delta={} column_vector_serial_label={} row_documents_delta={}",
            report.vector.batches,
            report.vector.lanes,
            report.vector.values_decoded,
            report.vector.staged_rows_merged,
            report.vector.segments_pruned,
            report.vector.partitions,
            report.vector.workers,
            if report.vector.last_serial_label.is_empty() {
                "none"
            } else {
                report.vector.last_serial_label
            },
            report.vector.row_documents_built,
        ))
    })?;
    append_measurement_scopes(plan, report, controls)?;
    append_observed_reads(plan, report.reads, controls)?;
    if let Some(reason) = controls.hybrid_fallback() {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(" hybrid_fallback={reason}"))
        })?;
    }
    if let Some((entries, proof)) = controls.order_proof() {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " order_proof_entries={entries} order_proof={proof}"
            ))
        })?;
    }
    if let Some(page) = controls
        .ordered_page()
        .filter(|_| report.ordered_join.is_none())
    {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " actual_access_path={} actual_fallback_reason={} order_index_entries={} order_rows={}",
                page.path, page.fallback, page.entries, page.rows
            ))
        })?;
    }
    if let Some(counts) = report.ordered_join {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " actual_join_strategy=ordered_index_nested_loop order_index_entries={} order_entries_skipped={} order_rows={} order_base_fetches=0 dimension_probes={} dimension_base_fetches={} intermediate_rows={} joined_rows={}",
                counts.order_index_entries, counts.order_index_entries.saturating_sub(counts.order_rows), counts.order_rows,
                counts.dimension_probes, counts.dimension_base_fetches, counts.intermediate_rows, counts.joined_rows,
            ))
        })?;
    }
    if let Some(work) = report.scalar_join {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " actual_join_strategy={} join_left_rows={} join_right_rows={} join_matched_rows={} join_output_rows={}",
                work.operator, work.left_rows, work.right_rows, work.matched_rows, work.output_rows,
            ))
        })?;
    }
    Ok(())
}

fn append_measurement_scopes(
    plan: &mut super::query_explain::PlanText,
    report: &ExplainAnalyzeReport,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), CassieError> {
    plan.try_append(controls, |allocation| {
        allocation.format(format_args!(
            " operator_actual_counts_scope={} operator_elapsed_scope={STATEMENT_TIME_SCOPE} runtime_diagnostics_scope={RUNTIME_WINDOW_SCOPE} statement_peak_accounted_memory_bytes={}",
            report.operator_actual_counts_scope(),
            report.statement_peak_accounted_memory_bytes,
        ))
    })?;
    if let Some(work) = report.observed_operator_work() {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " observed_operator_work={}:order_index_entries:{},order_rows:{},dimension_probes:{},dimension_base_fetches:{},intermediate_rows:{},fully_joined_rows:{},joined_rows:{}",
                work.operator, work.order_index_entries, work.order_rows, work.dimension_probes,
                work.dimension_base_fetches, work.intermediate_rows, work.fully_joined_rows, work.joined_rows,
            ))
        })?;
    }
    Ok(())
}

fn append_observed_reads(
    plan: &mut super::query_explain::PlanText,
    reads: StatementReadCounts,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), CassieError> {
    if let Some(source) = reads.source() {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " observed_source_path={} observed_source_rows={} observed_source_storage={}",
                source.path.as_str(),
                source.rows,
                source.storage_mode.as_str(),
            ))
        })?;
    }
    if let Some(work) = reads.typed_work() {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " typed_batches={} typed_input_rows={} typed_selected_rows={} typed_output_rows={} typed_heap_lane_batches={} typed_document_batches={} typed_column_batches={} typed_encoded_batches={} typed_replay_batches={}",
                work.batches, work.input_rows, work.selected_rows, work.output_rows,
                work.heap_lane_batches, work.document_batches, work.column_batches,
                work.encoded_batches, work.replay_batches,
            ))
        })?;
    }
    if let Some(reason) = reads.typed_decline_reason() {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(" typed_decline_reason={reason}"))
        })?;
    }
    let typed = reads.typed_aggregate;
    if typed.attempts != 0 {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " typed_aggregate_attempts={} typed_aggregate_declines={} typed_aggregate_completions={}",
                typed.attempts, typed.declines, typed.completions,
            ))
        })?;
    }
    let typed = reads.typed_grouped_aggregate;
    if typed.attempts != 0 {
        plan.try_append(controls, |allocation| {
            allocation.format(format_args!(
                " typed_grouped_aggregate_attempts={} typed_grouped_aggregate_declines={} typed_grouped_aggregate_completions={}",
                typed.attempts, typed.declines, typed.completions,
            ))
        })?;
    }
    Ok(())
}

fn actual_operator_diagnostics(
    physical: &crate::planner::physical::PhysicalPlan,
    report: &ExplainAnalyzeReport,
    allocation: &mut super::query_explain::allocation::PlanAllocation<'_>,
) -> Result<String, cassie_runtime::CassieError> {
    if physical.operators.is_empty() {
        return allocation.text("Command");
    }
    let mut operators = allocation.vector(physical.operators.len())?;
    for operator in &physical.operators {
        let actual = operator_actual(
            allocation.format(format_args!("{operator:?}"))?,
            physical,
            report,
        );
        operators.push(allocation.format(format_args!(
            "{}:rows_in:{} rows_out:{} elapsed_ms:{} storage_reads:{} storage_writes:{} temp_writes:{} candidates:{} results:{}",
            actual.operator, actual.rows_in, actual.rows_out, actual.elapsed_ms, actual.storage_reads, actual.storage_writes,
            actual.temp_writes, actual.candidates, actual.results,
        ))?);
    }
    allocation.join(operators.iter().map(String::as_str), "|")
}

pub(crate) fn structured_analyze(
    physical: &crate::planner::physical::PhysicalPlan,
    report: &ExplainAnalyzeReport,
    allocation: &mut super::query_explain::allocation::PlanAllocation<'_>,
) -> Result<QueryPlanAnalyze, cassie_runtime::CassieError> {
    let mut operator_actuals = allocation.vector(physical.operators.len().max(1))?;
    if physical.operators.is_empty() {
        operator_actuals.push(operator_actual(
            allocation.text("Command")?,
            physical,
            report,
        ));
    } else {
        for operator in &physical.operators {
            operator_actuals.push(operator_actual(
                allocation.format(format_args!("{operator:?}"))?,
                physical,
                report,
            ));
        }
    }
    Ok(QueryPlanAnalyze {
        actual_rows: report.result.row_count(),
        actual_ms: report.elapsed_ms,
        statement_peak_accounted_memory_bytes: report.statement_peak_accounted_memory_bytes,
        operator_actuals,
        operator_actual_counts_scope: report.operator_actual_counts_scope(),
        operator_elapsed_scope: STATEMENT_TIME_SCOPE,
        runtime_diagnostics_scope: RUNTIME_WINDOW_SCOPE,
        observed_operator_work: report.observed_operator_work(),
        observed_scalar_join: report.scalar_join,
        diagnostics: structured_analyze_diagnostics(report),
        source_read: report.reads.source(),
        typed_work: report.reads.typed_work(),
        typed_decline_reason: report.reads.typed_decline_reason(),
        typed_aggregate: report.reads.typed_aggregate,
        typed_grouped_aggregate: (report.reads.typed_grouped_aggregate.attempts != 0)
            .then_some(report.reads.typed_grouped_aggregate),
        grouped_star: (report.reads.grouped_star.completed > 0)
            .then_some(report.reads.grouped_star),
    })
}

fn operator_actual(
    operator: String,
    physical: &crate::planner::physical::PhysicalPlan,
    report: &ExplainAnalyzeReport,
) -> QueryPlanOperatorActual {
    if let Some(counts) = report.ordered_join {
        let (input, output, reads, candidates) = match operator.as_str() {
            "Scan" => (
                counts.order_index_entries,
                counts.order_rows,
                counts.order_index_entries,
                counts.order_index_entries,
            ),
            "Join" => (
                counts.order_rows,
                counts.fully_joined_rows,
                counts.dimension_probes + counts.dimension_base_fetches,
                counts.dimension_probes,
            ),
            "Filter" => (counts.fully_joined_rows, counts.joined_rows, 0, 0),
            _ => (counts.joined_rows, counts.joined_rows, 0, 0),
        };
        return QueryPlanOperatorActual {
            operator,
            rows_in: input as u64,
            rows_out: output,
            elapsed_ms: report.elapsed_ms,
            storage_reads: reads as u64,
            storage_writes: 0,
            temp_writes: 0,
            candidates: candidates as u64,
            results: output as u64,
        };
    }
    QueryPlanOperatorActual {
        operator,
        rows_in: physical.estimates.scan_rows,
        rows_out: report.result.row_count(),
        elapsed_ms: report.elapsed_ms,
        storage_reads: report.deltas.runtime.storage_reads,
        storage_writes: report.deltas.runtime.storage_writes,
        temp_writes: report.deltas.runtime.temp_writes,
        candidates: report.deltas.runtime.candidate_count,
        results: report.deltas.runtime.result_count,
    }
}

fn structured_analyze_diagnostics(report: &ExplainAnalyzeReport) -> QueryPlanAnalyzeDiagnostics {
    QueryPlanAnalyzeDiagnostics {
        plan_cache_hits: report.deltas.plan_cache_hits,
        plan_cache_misses: report.deltas.plan_cache_misses,
        storage_reads: report.deltas.runtime.storage_reads,
        storage_writes: report.deltas.runtime.storage_writes,
        temp_writes: report.deltas.runtime.temp_writes,
        candidate_count: report.deltas.runtime.candidate_count,
        result_count: report.deltas.runtime.result_count,
        parallel_aggregations: report.deltas.parallel_aggregations,
        parallel_aggregation_fallback: report.deltas.parallel_aggregation_fallbacks,
        parallel_aggregation_workers: report.deltas.parallel_aggregation_workers,
        parallel_aggregation_groups: report.deltas.parallel_aggregation_groups,
        adaptive_plan_decisions: report.deltas.adaptive_plan_decisions,
        adaptive_plan_selected: report.deltas.adaptive_plan_selected,
        operator_switch_attempts: report.deltas.operator_switch_attempts,
        operator_switch_success: report.deltas.operator_switch_successes,
        operator_switch_skips: report.deltas.operator_switch_skips,
        operator_switch_fallbacks: report.deltas.operator_switch_fallbacks,
    }
}

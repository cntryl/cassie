use super::{Arc, Cassie, CassieSession, Instant};
use crate::app::query_explain::QueryExplainOutput;
use crate::app::query_metrics::{
    append_explain_analyze, structured_analyze, ExplainAnalyzeDeltas, ExplainAnalyzeReport,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;

impl Cassie {
    pub(in crate::app) fn explain_statement(
        &self,
        session: &CassieSession,
        statement: crate::sql::ast::ParsedStatement,
        parameters: (Vec<crate::types::Value>, &[i32]),
        analyze: bool,
        scope: (
            &QueryExecutionControls,
            Option<&crate::app::FailureAuthority>,
        ),
    ) -> Result<QueryResult, CassieError> {
        Ok(self
            .explain_statement_output_with_parameter_oids(
                session, statement, parameters, analyze, scope,
            )?
            .into_parts()
            .0)
    }

    pub(super) fn explain_statement_output(
        &self,
        session: &CassieSession,
        statement: crate::sql::ast::ParsedStatement,
        mut params: Vec<crate::types::Value>,
        analyze: bool,
        scope: (
            &QueryExecutionControls,
            Option<&crate::app::FailureAuthority>,
        ),
    ) -> Result<QueryExplainOutput, CassieError> {
        let mut parameter_type_oids = crate::app::query_parameters::parameter_type_oids(&params);
        // A string is read as what the statement compares it with, as in a run.
        for (index, oid) in crate::app::query_parameters::canonicalize_string_parameters(
            &statement,
            self,
            session,
            &mut params,
        ) {
            parameter_type_oids[index] = oid;
        }
        self.explain_statement_output_with_parameter_oids(
            session,
            statement,
            (params, &parameter_type_oids),
            analyze,
            scope,
        )
    }

    fn explain_statement_output_with_parameter_oids(
        &self,
        session: &CassieSession,
        statement: crate::sql::ast::ParsedStatement,
        parameters: (Vec<crate::types::Value>, &[i32]),
        analyze: bool,
        scope: (
            &QueryExecutionControls,
            Option<&crate::app::FailureAuthority>,
        ),
    ) -> Result<QueryExplainOutput, CassieError> {
        let (controls, authority) = scope;
        controls.with_partial_explain(analyze, |controls| {
            self.explain_output_inner(
                session,
                statement,
                parameters,
                analyze,
                (controls, authority),
            )
        })
    }

    fn explain_output_inner(
        &self,
        session: &CassieSession,
        statement: crate::sql::ast::ParsedStatement,
        parameters: (Vec<crate::types::Value>, &[i32]),
        analyze: bool,
        scope: (
            &QueryExecutionControls,
            Option<&crate::app::FailureAuthority>,
        ),
    ) -> Result<QueryExplainOutput, CassieError> {
        let (controls, authority) = scope;
        let statement = self.explain_target(session, statement)?;
        let (params, parameter_type_oids) = parameters;
        let admitted = crate::app::query_parameters::admit_parameter_types(
            self,
            Some(session),
            &statement,
            crate::sql::PrivateParameterTypeInput::Embedded {
                effective: parameter_type_oids,
                values: &params,
            },
            controls,
        )?;
        let parameter_type_oids = admitted
            .as_ref()
            .map_or(parameter_type_oids, |types| types.types());
        let observed = analyze.then(|| controls.observe_ordered_join());
        let controls = observed.as_ref().unwrap_or(controls);
        let before = analyze.then(|| self.runtime.snapshot());
        let physical = self.compile_physical_plan_with_parameter_oids(
            statement,
            Some(session),
            Some(controls),
            parameter_type_oids,
        )?;
        crate::app::query_parameters::validate_plan_parameters(
            &physical.logical,
            &self.catalog,
            &self.binding_context_for_session(Some(session)),
            parameter_type_oids,
        )?;
        crate::executor::check_plan_constants(&physical.logical, controls)?;
        let graph = crate::app::query_explain::graph_lines(self, Some(session), &physical);
        let mut plan = crate::app::query_explain::plan_line(
            self,
            &physical,
            &graph,
            (Some(session), &params),
            controls,
        )?;
        let named_rows = crate::app::query_explain::NamedRows::of(
            self,
            session,
            (&physical, &params),
            &mut plan,
            controls,
        )?;
        let mut structured =
            crate::app::query_explain::structured_plan(self, &physical, &graph, controls)?;

        let report = before
            .map(|before| {
                self.run_explain_analyze(
                    session,
                    &physical,
                    params,
                    parameter_type_oids,
                    (controls, authority),
                    &before,
                )
            })
            .transpose()?;
        let retired = report
            .as_ref()
            .and_then(|_| controls.rest_explain_report_controls());
        let controls = retired.as_ref().unwrap_or(controls);
        #[cfg(test)]
        let test_controls = report.as_ref().map(|_| {
            crate::app::query_failure_converted_tests::on_explain_report_started(controls)
        });
        #[cfg(test)]
        let controls = test_controls.as_ref().unwrap_or(controls);

        let render = || {
            if let Some(report) = report {
                append_explain_analyze(&mut plan, &physical, &report, controls)?;
                if !graph.is_empty() {
                    plan.try_append(controls, |allocation| {
                        allocation
                            .format(format_args!(" graph_reads={}", report.deltas.graph.text()))
                    })?;
                }
                named_rows.append_count(&physical, &mut plan, controls)?;
                structured = structured.try_with_analyze_with(controls, |allocation| {
                    structured_analyze(&physical, &report, allocation)
                })?;
            }
            let mut result = QueryResult::try_builder(controls)?;
            result.try_push_column(&ColumnMeta::text("QUERY PLAN"))?;
            result.try_push_row(std::slice::from_ref(plan.value()))?;
            result.try_set_command("EXPLAIN")?;
            Ok(QueryExplainOutput::new(result.finish()?, structured))
        };
        render().map_err(|error| match error {
            CassieError::DeadlineExceeded if retired.is_some() => {
                CassieError::ExplainReportDeadlineExceeded
            }
            error => error,
        })
    }

    fn explain_target(
        &self,
        session: &CassieSession,
        statement: crate::sql::ast::ParsedStatement,
    ) -> Result<crate::sql::ast::ParsedStatement, CassieError> {
        Ok(match &statement.statement {
            crate::sql::ast::QueryStatement::SessionObject(
                crate::sql::ast::SessionObjectStatement::Execute(execute),
            ) => self.prepared_sql_query(session, execute)?,
            crate::sql::ast::QueryStatement::SessionObject(
                crate::sql::ast::SessionObjectStatement::DeclareCursor(declare),
            ) => (*declare.query).clone(),
            _ => statement,
        })
    }

    fn run_explain_analyze(
        &self,
        session: &CassieSession,
        physical: &Arc<crate::planner::physical::PhysicalPlan>,
        params: Vec<crate::types::Value>,
        parameter_type_oids: &[i32],
        scope: (
            &QueryExecutionControls,
            Option<&crate::app::FailureAuthority>,
        ),
        before: &crate::runtime::RuntimeMetricsSnapshot,
    ) -> Result<ExplainAnalyzeReport, CassieError> {
        let (controls, authority) = scope;
        self.runtime
            .record_adaptive_plan_decision(&physical.adaptive_plan);
        let feedback_keys = self.feedback_keys_for_plan(
            session.database.as_deref(),
            &session.cached_search_path(),
            physical,
        );
        self.observe_feedback_lookup(&feedback_keys);
        let window = crate::app::query_metrics::StatementWindow::open(controls);
        controls.statement_work().observe_source_reads();
        let reads_before = controls.statement_work().read_counts();
        let started_at = Instant::now();
        let vector_before = self.midge.column_vector_reads_for_diagnostics();
        let result = controls.with_explain_phase(
            cassie_runtime::request::ExplainPhase::Execution,
            None,
            || {
                self.execute_physical_statement_with_parameter_oids_for_operation(
                    session,
                    physical,
                    params,
                    parameter_type_oids,
                    (controls, authority),
                )
            },
        )?;
        let statement_peak_accounted_memory_bytes = controls.peak_query_memory_bytes();
        let reads = controls.statement_work().read_counts().since(reads_before);
        let vector = self
            .midge
            .column_vector_reads_for_diagnostics()
            .since(vector_before);
        let elapsed_ms = started_at.elapsed().as_millis();
        let after = self.runtime.snapshot();
        let deltas =
            ExplainAnalyzeDeltas::from_snapshots(before, &after, window.close(controls, false));
        self.record_explain_feedback(feedback_keys, &result, &deltas, elapsed_ms);
        Ok(ExplainAnalyzeReport {
            ordered_join: controls.ordered_join_counts(),
            scalar_join: controls.scalar_join_work(),
            result,
            elapsed_ms,
            statement_peak_accounted_memory_bytes,
            deltas,
            vector,
            column_vector_top_k: controls.column_vector_top_k_executed(),
            reads,
        })
    }

    fn record_explain_feedback(
        &self,
        feedback_keys: Vec<crate::runtime::RuntimeFeedbackKey>,
        result: &QueryResult,
        deltas: &ExplainAnalyzeDeltas,
        elapsed_ms: u128,
    ) {
        let elapsed_ms = elapsed_ms.try_into().unwrap_or(u64::MAX);
        self.record_feedback_for_keys(
            feedback_keys,
            &deltas.to_success_observation(result, elapsed_ms),
        );
    }
}

#[cfg(test)]
#[path = "query_explain_memory_tests.rs"]
mod memory_tests;

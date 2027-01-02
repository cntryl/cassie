use super::{binder, Arc, Cassie, CassieSession, RuntimeFeedbackKey, RuntimeFeedbackObservation};
use crate::runtime::RuntimeFeedbackMutation;
use crate::sql::ast::QueryStatement;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

pub(crate) const USER_SEARCH_PATH_ENTRY: &str = "$user";

impl Cassie {
    /// The session's `search_path` as name resolution sees it. Like
    /// PostgreSQL, `$user` names the schema matching the session role, and
    /// entries naming schemas that do not exist are skipped rather than
    /// rejected when the path is set.
    #[must_use]
    pub fn binding_search_path(&self, session: &CassieSession) -> Vec<String> {
        let database = session
            .current_database()
            .unwrap_or(self.default_database.as_str());
        super::session_schema::resolved_search_path(&self.catalog, database, session)
    }

    #[must_use]
    pub fn binding_context_for_session(
        &self,
        session: Option<&CassieSession>,
    ) -> cassie_binder::BindingContext {
        self.binding_context_using_catalog(session, &self.catalog)
    }

    pub(super) fn binding_context_using_catalog(
        &self,
        session: Option<&CassieSession>,
        catalog: &crate::catalog::Catalog,
    ) -> cassie_binder::BindingContext {
        let database = session
            .and_then(CassieSession::current_database)
            .unwrap_or(self.default_database.as_str());
        let search_path = session.map_or_else(
            || vec![crate::catalog::DEFAULT_SCHEMA.to_string()],
            |session| super::session_schema::resolved_search_path(catalog, database, session),
        );
        let context = if self.database_catalog_enforced() {
            cassie_binder::BindingContext::scoped(database.to_string(), search_path)
        } else {
            cassie_binder::BindingContext::unscoped(database.to_string(), search_path)
        };
        context
            .with_temporary_schema(session.and_then(CassieSession::temporary_schema))
            .with_no_schema_selected(session.is_some_and(|session| {
                super::session_schema::selected_schemas(catalog, database, session).is_empty()
            }))
            .with_unqualified_database(self.default_database.clone())
            .with_temporal_session(session.and_then(CassieSession::binding_temporal_session))
    }

    pub(crate) fn user_functions_for_session(
        &self,
        session: Option<&CassieSession>,
    ) -> std::collections::HashMap<String, crate::catalog::FunctionMeta> {
        let context = self.binding_context_for_session(session);
        crate::catalog::function_resolution::functions_for_scope(
            &self.catalog.list_functions(),
            &context.database,
            &context.search_path,
            context.scopes_database_objects(),
        )
    }

    pub(crate) fn feedback_keys_for_plan(
        &self,
        database: Option<&str>,
        search_path: &[String],
        physical: &crate::planner::physical::PhysicalPlan,
    ) -> Vec<RuntimeFeedbackKey> {
        let schema_epoch = self.runtime.schema_epoch();
        let (read_family, index) = match physical.read.selected_index.as_deref() {
            Some(name) => (
                "index_read",
                self.catalog.get_index(&physical.collection, name),
            ),
            None => ("row_scan", None),
        };
        let mut keys = vec![crate::runtime::normalized_feedback_key(
            database.map(str::to_owned),
            search_path.to_owned(),
            schema_epoch,
            &physical.collection,
            read_family,
            &physical.logical,
            index.as_ref(),
        )];

        for (operator, family) in [
            (
                cassie_planner::physical::Operator::VectorSearch,
                "vector_search",
            ),
            (
                cassie_planner::physical::Operator::FullTextSearch,
                "fulltext_search",
            ),
            (cassie_planner::physical::Operator::Join, "join"),
            (cassie_planner::physical::Operator::Aggregate, "aggregate"),
        ] {
            if physical.operators.contains(&operator) {
                // These operators share the read's relation and predicate
                // shape. Only the leading read key carries an index shape.
                let read_key = &keys[0];
                let key = RuntimeFeedbackKey {
                    schema_epoch,
                    database: read_key.database.clone(),
                    search_path: read_key.search_path.clone(),
                    collection: read_key.collection.clone(),
                    operator_family: family.to_owned(),
                    relation_set: read_key.relation_set.clone(),
                    predicate_shape_hash: read_key.predicate_shape_hash,
                    index_shape_hash: None,
                };
                keys.push(key);
            }
        }

        keys
    }

    pub(crate) fn observe_feedback_lookup(&self, keys: &[RuntimeFeedbackKey]) {
        for key in keys {
            let _ = self.runtime.feedback_lookup(key);
        }
    }

    pub(crate) fn persist_runtime_feedback(&self) {
        // Every in-memory record is written, so nothing queued remains.
        self.feedback_pending.lock().discard();
        let records = self.runtime.feedback_records_for_persistence();
        let persisted = self.midge.replace_runtime_feedback_records(&records);
        self.feedback_reconciliation_required
            .store(persisted.is_err(), std::sync::atomic::Ordering::SeqCst);
        self.runtime
            .record_storage_access("schema", true, persisted.is_ok());
    }

    pub(super) fn persist_runtime_feedback_mutation(
        &self,
        mutation: &RuntimeFeedbackMutation,
    ) -> Result<(), CassieError> {
        let reconcile = self
            .feedback_reconciliation_required
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        let persisted = if reconcile {
            let records = self.runtime.feedback_records_for_persistence();
            self.midge.replace_runtime_feedback_records(&records)
        } else {
            self.midge.apply_runtime_feedback_mutation(mutation)
        };
        if persisted.is_err() {
            self.feedback_reconciliation_required
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.runtime
            .record_storage_access("schema", true, persisted.is_ok());
        persisted.map_err(CassieError::from)
    }

    pub(crate) fn record_feedback_for_keys(
        &self,
        keys: Vec<RuntimeFeedbackKey>,
        observation: &RuntimeFeedbackObservation,
    ) {
        // Recording and queueing under one guard keeps a key's queued record
        // in the order its in-memory record changed. Storage is not touched.
        #[cfg(not(feature = "transport-test-hooks"))]
        let mut pending = self.feedback_pending.lock();
        #[cfg(feature = "transport-test-hooks")]
        let mut pending = {
            use crate::runtime::pgwire_admission_probe::{measure_feedback_lock, FeedbackLock};
            measure_feedback_lock(FeedbackLock::Pending, || self.feedback_pending.lock())
        };
        for key in keys {
            pending.queue(self.runtime.record_feedback_mutation(&key, observation));
        }
    }

    fn feedback_planned_candidate(
        &self,
        database: Option<&str>,
        search_path: Vec<String>,
        collection: &str,
        logical: &crate::planner::logical::LogicalPlan,
        candidate: &cassie_planner::physical::ReadOperatorCandidate,
    ) -> (RuntimeFeedbackKey, crate::runtime::OperatorFeedbackEstimate) {
        let key = crate::runtime::normalized_feedback_key(
            database.map(str::to_string),
            search_path,
            self.runtime.schema_epoch(),
            collection,
            candidate.operator_family,
            logical,
            candidate.index.as_ref(),
        );
        let estimate = self.runtime.operator_feedback_estimate(
            &key,
            candidate.base_cost,
            candidate.estimated_rows,
        );
        self.runtime.record_operator_feedback_estimate(&estimate);
        (key, estimate)
    }

    fn select_operator_feedback_plan(
        &self,
        database: Option<&str>,
        search_path: &[String],
        collection: &str,
        logical: &crate::planner::logical::LogicalPlan,
        selection: &cassie_planner::physical::ReadOperatorSelection,
    ) -> (
        Option<String>,
        cassie_planner::physical::OperatorFeedbackPlanDiagnostics,
    ) {
        let Some(base_candidate) = selection
            .candidates
            .iter()
            .find(|candidate| candidate.base_selected)
            .or_else(|| selection.candidates.first())
        else {
            return (
                selection.base_selected_index.clone(),
                cassie_planner::physical::OperatorFeedbackPlanDiagnostics::default(),
            );
        };

        let (_base_key, base_estimate) = self.feedback_planned_candidate(
            database,
            search_path.to_owned(),
            collection,
            logical,
            base_candidate,
        );
        let mut chosen_candidate = base_candidate;
        let mut chosen_estimate = base_estimate.clone();
        let mut chosen_cost = if base_estimate.state == "used" {
            base_estimate.adjusted_cost
        } else {
            base_candidate.base_cost
        };

        for candidate in selection
            .candidates
            .iter()
            .filter(|candidate| !candidate.base_selected)
        {
            let (_key, estimate) = self.feedback_planned_candidate(
                database,
                search_path.to_owned(),
                collection,
                logical,
                candidate,
            );
            if estimate.state == "used" && estimate.adjusted_cost < chosen_cost {
                chosen_candidate = candidate;
                chosen_cost = estimate.adjusted_cost;
                chosen_estimate = estimate;
            }
        }

        let diagnostics = if chosen_estimate.state == "used" {
            cassie_planner::physical::OperatorFeedbackPlanDiagnostics {
                state: "used".to_string(),
                reason: chosen_estimate.reason.to_string(),
                base_candidate: base_candidate.label.clone(),
                selected_candidate: chosen_candidate.label.clone(),
                base_selected_cost: base_candidate.base_cost,
                adjusted_selected_cost: chosen_cost,
                confidence_bps: chosen_estimate.confidence_bps,
                age_ms: chosen_estimate.age_ms,
                samples: chosen_estimate.samples,
                outlier_samples: chosen_estimate.outlier_samples,
            }
        } else {
            cassie_planner::physical::OperatorFeedbackPlanDiagnostics {
                state: "ignored".to_string(),
                reason: base_estimate.reason.to_string(),
                base_candidate: base_candidate.label.clone(),
                selected_candidate: base_candidate.label.clone(),
                base_selected_cost: base_candidate.base_cost,
                adjusted_selected_cost: base_candidate.base_cost,
                confidence_bps: base_estimate.confidence_bps,
                age_ms: base_estimate.age_ms,
                samples: base_estimate.samples,
                outlier_samples: base_estimate.outlier_samples,
            }
        };

        (chosen_candidate.selected_index.clone(), diagnostics)
    }

    pub(crate) fn compile_physical_plan(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        session: Option<&CassieSession>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Arc<crate::planner::physical::PhysicalPlan>, CassieError> {
        self.compile_physical_plan_with_parameter_oids(parsed, session, controls, &[])
    }

    pub(super) fn compile_physical_plan_with_parameter_oids(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        session: Option<&CassieSession>,
        controls: Option<&QueryExecutionControls>,
        parameter_type_oids: &[i32],
    ) -> Result<Arc<crate::planner::physical::PhysicalPlan>, CassieError> {
        let context = self.binding_context_for_session(session);
        let mut bound =
            self.bind_for_physical_plan(parsed, &context, controls, parameter_type_oids)?;
        // Table writes have a single collection source. The optimizer only
        // uses statistics for joins, and the physical builder returns a
        // command plan before it reads statistics. Only the operator
        // candidates need the table's live estimates here.
        let table_write = matches!(
            &bound.statement.statement,
            QueryStatement::Insert(_) | QueryStatement::Update(_) | QueryStatement::Delete(_)
        );
        let cardinality_snapshot = (!table_write).then(|| self.catalog.cardinality_snapshot());
        let empty_stats = std::collections::HashMap::new();
        let cardinality_stats = cardinality_snapshot.as_ref().unwrap_or(&empty_stats);
        let mut logical = crate::planner::logical::plan(&bound)?;
        crate::planner::logical::rewrite_reserved_id_references(&mut logical, &self.catalog);
        let fallback_controls;
        let source_controls = if let Some(controls) = controls {
            controls
        } else {
            fallback_controls = self.runtime.query_controls(std::time::Instant::now());
            &fallback_controls
        };
        let _cte_memory =
            crate::planner::cte_inlining::inline(&mut logical, &self.catalog, source_controls)?;
        let _constant_memory =
            crate::planner::constant_sources::inline(&mut logical, source_controls)?;
        let ordered_join = self.ordered_join_source_index(session, &logical)?;
        let optimized = if ordered_join.is_some() {
            logical
        } else {
            crate::planner::optimizer::connect_relations(&mut logical, &self.catalog);
            crate::planner::optimizer::optimize_with_stats(logical, cardinality_stats)
        };
        if let Some(index) = self.logical_materialized_view_index(&optimized, parameter_type_oids) {
            bound.indexes.push(index);
        }
        let not_null_fields = self.catalog.not_null_fields(&optimized.collection);
        let select = |stats: &std::collections::HashMap<_, _>| {
            cassie_planner::physical::read_operator_selection(
                &optimized,
                bound.indexes.as_slice(),
                &not_null_fields,
                stats,
            )
        };
        let selection = if table_write {
            self.catalog.read_cardinality_stats(select)
        } else {
            select(cardinality_stats)
        };
        let (operator_selected_index, operator_feedback) = self.select_operator_feedback_plan(
            session.and_then(CassieSession::current_database),
            &context.search_path,
            &optimized.collection,
            &optimized,
            &selection,
        );
        let limits = self.runtime.limits();
        let adaptive_limits = cassie_planner::physical::AdaptiveExecutionLimits {
            enabled: limits.adaptive_execution_enabled,
            min_cost_savings_bps: limits.adaptive_min_cost_savings_bps,
            min_confidence_bps: limits.adaptive_min_confidence_bps,
        };
        let (selected_index, adaptive_plan) =
            cassie_planner::physical::select_adaptive_read_operator(
                &selection,
                operator_selected_index,
                &operator_feedback,
                adaptive_limits,
            );

        let mut physical: crate::planner::physical::PhysicalPlan =
            cassie_planner::physical::build_with_selection(
                optimized,
                bound.indexes.as_slice(),
                &not_null_fields,
                cardinality_stats,
                selected_index,
                operator_feedback,
                adaptive_plan,
            );
        if physical.read.covered_index {
            physical.read.covered_index = !self.covered_read_needs_rows(&physical.logical);
        }
        if let Some(index) = ordered_join {
            apply_ordered_join(&mut physical, index);
        }
        if physical.logical.command.is_none() {
            cassie_planner::physical::PlannedStatistics::track_nested_reads(
                &mut physical.statistics,
                &crate::planner::cte_reachability::plan_parts(&physical.logical),
                cardinality_stats,
                source_controls,
            )?;
        }
        physical.collection_schema = self.catalog.get_schema(&physical.logical.collection);
        Ok(Arc::new(physical))
    }

    fn bind_for_physical_plan(
        &self,
        mut parsed: crate::sql::ast::ParsedStatement,
        context: &cassie_binder::BindingContext,
        controls: Option<&QueryExecutionControls>,
        parameter_type_oids: &[i32],
    ) -> Result<binder::BoundStatement, CassieError> {
        binder::values::bind_input_types(&mut parsed, parameter_type_oids)?;
        binder::coerce_parameterized_boolean_case_results(&mut parsed, parameter_type_oids);
        let mut bound =
            binder::bind_initial_with_controls(parsed, &self.catalog, context, controls)?;
        if let Some(controls) = controls {
            if controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            if controls.is_timed_out() {
                return Err(CassieError::DeadlineExceeded);
            }
        }
        binder::bind_boolean_parameters(
            &mut bound.statement,
            &self.catalog,
            context,
            parameter_type_oids,
        )?;
        binder::bind_generated_source_inputs(
            &mut bound.statement,
            &self.catalog,
            context,
            parameter_type_oids,
        )?;
        crate::sql::pagination::validate_statement(
            &mut bound.statement,
            Some(parameter_type_oids),
        )?;
        Ok(bound)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn feedback_record_for_diagnostics(
        &self,
        key: &RuntimeFeedbackKey,
    ) -> Option<crate::runtime::RuntimeFeedbackRecord> {
        self.runtime.feedback_record(key)
    }

    #[doc(hidden)]
    pub fn read_operator_feedback_key_for_diagnostics(
        &self,
        session: &CassieSession,
        sql: &str,
        candidate_index: Option<&str>,
    ) -> Result<RuntimeFeedbackKey, CassieError> {
        let parsed = self.parse_statement_for_session(Some(session), sql)?;
        let context = self.binding_context_for_session(Some(session));
        let bound = binder::bind_with_context(parsed, &self.catalog, &context)?;
        let cardinality_stats = self.catalog.cardinality_snapshot();
        let mut logical_plan = crate::planner::logical::plan(&bound)?;
        crate::planner::logical::rewrite_reserved_id_references(&mut logical_plan, &self.catalog);
        let controls = self.runtime.query_controls(std::time::Instant::now());
        let _cte_memory =
            crate::planner::cte_inlining::inline(&mut logical_plan, &self.catalog, &controls)?;
        let _constant_memory =
            crate::planner::constant_sources::inline(&mut logical_plan, &controls)?;
        crate::planner::optimizer::connect_relations(&mut logical_plan, &self.catalog);
        let logical =
            crate::planner::optimizer::optimize_with_stats(logical_plan, &cardinality_stats);
        let selection = cassie_planner::physical::read_operator_selection(
            &logical,
            bound.indexes.as_slice(),
            &self.catalog.not_null_fields(&logical.collection),
            &cardinality_stats,
        );
        let candidate = selection
            .candidates
            .iter()
            .find(|candidate| match candidate_index {
                Some(index_name) => candidate.selected_index.as_deref().is_some_and(|selected| {
                    selected.eq_ignore_ascii_case(index_name)
                        || crate::catalog::name_matches(selected, index_name)
                        || crate::catalog::name_matches(index_name, selected)
                }),
                None => candidate.selected_index.is_none(),
            })
            .ok_or_else(|| {
                CassieError::Planner("operator feedback candidate not available".to_string())
            })?;
        Ok(crate::runtime::normalized_feedback_key(
            session.database.clone(),
            session.cached_search_path(),
            self.runtime.schema_epoch(),
            &logical.collection,
            candidate.operator_family,
            &logical,
            candidate.index.as_ref(),
        ))
    }

    #[doc(hidden)]
    pub fn seed_feedback_for_diagnostics(
        &self,
        key: &RuntimeFeedbackKey,
        observation: &RuntimeFeedbackObservation,
    ) -> Result<(), CassieError> {
        let _persistence = self.feedback_persistence_lock.lock();
        let mutation = self.runtime.record_feedback_mutation(key, observation);
        self.persist_runtime_feedback_mutation(&mutation)
    }

    #[doc(hidden)]
    pub fn clear_feedback_for_diagnostics(&self) {
        let _persistence = self.feedback_persistence_lock.lock();
        self.feedback_pending.lock().discard();
        self.runtime.clear_feedback();
    }

    #[doc(hidden)]
    pub fn reload_feedback_from_storage_for_diagnostics(&self) -> Result<(), CassieError> {
        let _persistence = self.feedback_persistence_lock.lock();
        self.hydrate_runtime_feedback()
    }
}

fn apply_ordered_join(physical: &mut crate::planner::physical::PhysicalPlan, index: String) {
    physical.join.strategy = Some("ordered_index_nested_loop".into());
    physical.join.enumeration = "ordered_source".into();
    physical.join.properties.bounded = true;
    physical.join.properties.parameterized = true;
    physical.join.sort_required = false;
    physical.join.fallback_reason = None;
    physical.join.vectorized.candidate = false;
    physical.read.access_path = cassie_planner::physical::ReadAccessPath::OrderedBoundedScan;
    physical.read.early_stop = cassie_planner::physical::EarlyStopMode::JoinedLimit;
    physical.read.fallback_reason = None;
    physical.read.access_path_reason = "ordered-source-unique-probes".into();
    physical.read.selected_index = Some(index);
    physical.read.covered_index = true;
    physical.top_k.mode = cassie_planner::physical::TopKMode::Storage;
    physical
        .operators
        .retain(|op| !matches!(op, cassie_planner::physical::Operator::Sort));
}

#[cfg(test)]
#[path = "query_feedback/cardinality_tests.rs"]
mod cardinality_tests;
#[cfg(test)]
#[path = "feedback_attribution_tests.rs"]
mod feedback_attribution_tests;

#[cfg(test)]
#[path = "query_feedback/shape_tests.rs"]
mod shape_tests;

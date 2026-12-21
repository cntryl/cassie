use super::query_explain::QueryExplainOutput;
use cassie_runtime::cache::{ExecutionMode, PlanCacheKey};
#[path = "query_explain_entry.rs"]
mod query_explain_entry;
use super::current_time_millis;
use super::query_cache;
use super::Arc;
use super::Cassie;
use super::CassieSession;
use super::Instant;
use super::PlanCacheProvenance;
use super::QueryStatement;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::unsupported_sql_error;
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;
// Discard compiled plans from earlier Boolean/conditional binding and literal-only pagination.
// Alias namespaces, expression bounds, concrete integer signatures and numeric
// unary binding, FETCH pagination, set quantifiers, typed VALUES and explicit
// Catalog read-model schemas and scalar helper signatures share this rebuildable compiled-plan cache epoch.
// Exact admitted parameter OIDs and distinct JSONB semantics also namespace rebuildable plans.
// Graph identifier binding and typed key-part argument admission require fresh bound plans.
// Nested output shapes and wildcard positions are resolved by the binder.
const PLAN_CACHE_COST_MODEL_VERSION: u32 = 38;

pub(super) struct QueryCacheContext {
    pub(super) is_select: bool,
    pub(super) cache_key: Option<PlanCacheKey>,
    pub(super) exec_cache_key: Option<cassie_runtime::cache::ExecutionResultCacheKey>,
    _key_memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
}

pub(super) struct QueryFeedbackCapture {
    keys: Option<Vec<crate::runtime::RuntimeFeedbackKey>>,
    window: super::query_metrics::StatementWindow,
    started_at: Instant,
}

impl Cassie {
    fn is_query_cacheable(statement: &QueryStatement) -> bool {
        let QueryStatement::Select(select) = statement else {
            return false;
        };
        if select
            .ctes
            .iter()
            .any(crate::sql::binder::cte_bodies::cte_is_modifying)
        {
            return false;
        }
        let encoded = serde_json::to_string(select).unwrap_or_default();
        !["current_user", "session_user", "current_role"]
            .iter()
            .any(|function| encoded.contains(function))
            && !crate::sql::functions::temporal_clock_dependent(&encoded)
    }

    pub(super) fn plan_cache_key_from_fingerprint(
        &self,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
        mode: ExecutionMode,
        database: Option<String>,
        search_path: &[String],
    ) -> PlanCacheKey {
        PlanCacheKey {
            sql_fingerprint: super::query_parameters::parameter_cache_fingerprint(
                sql_fingerprint,
                parameter_type_oids,
            ),
            schema_epoch: self.runtime.schema_epoch(),
            data_epoch: self.runtime.data_epoch(),
            index_feedback_epoch: self.runtime.index_feedback_epoch(),
            cost_model_version: PLAN_CACHE_COST_MODEL_VERSION,
            adaptive_config_hash: self.adaptive_config_hash(),
            parameter_shape: super::query_parameters::parameter_shape_for_oids(parameter_type_oids),
            mode,
            database,
            search_path: search_path.to_owned(),
            dml_target: None,
            dml_target_identity: 0,
            dml_target_revision: 0,
            dml_catalog_epoch: 0,
            dml_parameter_oids: Vec::new(),
        }
    }

    pub(super) fn is_prepared_dml_statement(statement: &QueryStatement) -> bool {
        matches!(
            statement,
            QueryStatement::Insert(_)
                | QueryStatement::Update(_)
                | QueryStatement::Delete(_)
                | QueryStatement::Merge(_)
        )
    }

    fn prepared_dml_target_path(
        parsed: &crate::sql::ast::ParsedStatement,
    ) -> Option<&crate::sql::ast::IdentifierPath> {
        match &parsed.statement {
            QueryStatement::Insert(statement) => Some(&statement.table),
            QueryStatement::Update(statement) => Some(&statement.table),
            QueryStatement::Delete(statement) => Some(&statement.table),
            QueryStatement::Merge(statement) => Some(&statement.table),
            _ => None,
        }
    }

    fn live_prepared_dml_target(
        &self,
        parsed: &crate::sql::ast::ParsedStatement,
        session: &CassieSession,
    ) -> Result<Option<(String, u64, u64, u64)>, CassieError> {
        let Some(path) = Self::prepared_dml_target_path(parsed) else {
            return Ok(None);
        };
        let context = self.binding_context_for_session(Some(session));
        let resolved =
            crate::sql::binder::resolve_relation_path(path, &self.publication_catalog, &context)?;
        let Some(meta) = self.publication_catalog.get_collection(&resolved) else {
            return Ok(None);
        };
        if meta.storage_id == 0 {
            return Ok(None);
        }
        // Row-only writes update data epochs and derived catalog bookkeeping,
        // but not the live SQL catalog epoch used for physical plan authority.
        // Schema/DDL publication advances runtime.schema_epoch instead.
        let catalog_epoch = self.runtime.schema_epoch();
        Ok(Some((
            resolved,
            meta.storage_id,
            meta.row_type_revision,
            catalog_epoch,
        )))
    }

    pub(super) fn dml_plan_cache_key_from_fingerprint(
        &self,
        parsed: &crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
        database: Option<String>,
        search_path: &[String],
        session: &CassieSession,
    ) -> Option<PlanCacheKey> {
        if !Self::is_prepared_dml_statement(&parsed.statement)
            || self.catalog_owner.is_some()
            || session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return None;
        }
        let (target, identity, revision, catalog_epoch) = self
            .live_prepared_dml_target(parsed, session)
            .ok()
            .flatten()?;
        let mut key = self.plan_cache_key_from_fingerprint(
            sql_fingerprint,
            parameter_type_oids,
            ExecutionMode::ExtendedQuery,
            database,
            search_path,
        );
        // A physical DML plan is independent of row data epochs.
        key.data_epoch = 0;
        key.dml_target = Some(target);
        key.dml_target_identity = identity;
        key.dml_target_revision = revision;
        key.dml_catalog_epoch = catalog_epoch;
        key.dml_parameter_oids = parameter_type_oids.to_vec();
        Some(key)
    }

    pub(super) fn repeatable_descriptor_catalog(
        &self,
        session: &CassieSession,
    ) -> Option<crate::catalog::Catalog> {
        let snapshot = session
            .transaction_catalog_snapshot()?
            .catalog()
            .detached_transaction_snapshot();
        for old in snapshot.list_collections_canonical() {
            if old.storage_id == 0 {
                continue;
            }
            let Some(live) = self.publication_catalog.get_collection(&old.name) else {
                continue;
            };
            if live.storage_id != old.storage_id {
                continue;
            }
            let Some(schema) = self.publication_catalog.get_schema(&old.name) else {
                continue;
            };
            let fields = schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect();
            let constraints = self.publication_catalog.get_constraints(&old.name);
            snapshot.register_collection_meta_with_constraints(live, fields, constraints);
        }
        for enum_type in self.publication_catalog.list_enum_types() {
            snapshot.register_enum_type(enum_type);
        }
        Some(snapshot)
    }

    pub(super) fn repeatable_catalog_for_statement(
        &self,
        session: &CassieSession,
    ) -> Option<crate::catalog::Catalog> {
        self.repeatable_descriptor_catalog(session)
    }

    pub(super) fn repeatable_catalog_surface_query(
        parsed: &crate::sql::ast::ParsedStatement,
    ) -> bool {
        let sql = parsed.raw_sql.to_ascii_lowercase();
        [
            "information_schema",
            "pg_catalog",
            "pg_enum",
            "pg_type",
            "pg_class",
            "pg_namespace",
            "pg_attribute",
            "pg_constraint",
            "pg_indexes",
            "pg_tables",
            "pg_roles",
            "pg_views",
            "pg_matviews",
            "pg_proc",
            "pg_description",
            "pg_settings",
        ]
        .iter()
        .any(|name| sql.contains(name))
    }

    pub(super) fn validate_repeatable_snapshot_collection_identity(
        &self,
        session: &CassieSession,
        collection: &str,
    ) -> Result<(), CassieError> {
        let Some(snapshot) = session.transaction_catalog_snapshot() else {
            return Ok(());
        };
        if collection.is_empty() {
            return Ok(());
        }
        let old = snapshot.catalog().get_collection(collection);
        let live = self.publication_catalog.get_collection(collection);
        match (old, live) {
            (Some(old), Some(live))
                if old.storage_id != 0
                    && live.storage_id != 0
                    && old.storage_id != live.storage_id =>
            {
                Err(CassieError::Planner(
                    "repeatable-read target relation was replaced before this statement".to_owned(),
                ))
            }
            (Some(_), None) => Err(CassieError::Planner(
                "repeatable-read target relation is missing before this statement".to_owned(),
            )),
            _ => Ok(()),
        }
    }

    pub fn validate_prepared_dml_describe_authority(
        &self,
        session: &CassieSession,
        parsed: &crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
        describe_key: Option<&PlanCacheKey>,
    ) -> Result<(), CassieError> {
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return Ok(());
        }
        let Some(describe) = describe_key else {
            return Ok(());
        };
        if describe.dml_target.is_none() {
            return Ok(());
        }
        let live = self.dml_plan_cache_key_from_fingerprint(
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            session.database.clone(),
            &session.search_path(),
            session,
        );
        let live = match live {
            Some(live) => live,
            None => {
                return Err(CassieError::Planner(
                    "prepared DML target relation changed before authoritative Bind".to_owned(),
                ));
            }
        };
        if describe.dml_target.as_deref() != live.dml_target.as_deref()
            || describe.dml_target_identity != live.dml_target_identity
            || describe.dml_target_revision != live.dml_target_revision
            || describe.database != live.database
            || describe.search_path != live.search_path
            || describe.dml_parameter_oids != live.dml_parameter_oids
        {
            return Err(CassieError::Planner(
                "prepared DML target relation changed before authoritative Bind".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn revalidate_prepared_dml_plan_authority(
        &self,
        describe_key: Option<&PlanCacheKey>,
        live_key: Option<&PlanCacheKey>,
        session: &CassieSession,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        controls.check_interruption()?;
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return Ok(());
        }
        let (Some(describe), Some(live)) = (describe_key, live_key) else {
            if describe_key.is_some() && live_key.is_none() {
                return Err(CassieError::Planner(
                    "prepared DML target relation changed before authoritative Bind".to_owned(),
                ));
            }
            return Ok(());
        };
        if describe.dml_target.as_deref() != live.dml_target.as_deref()
            || describe.dml_target_identity != live.dml_target_identity
            || describe.dml_target_revision != live.dml_target_revision
            || describe.database != live.database
            || describe.search_path != live.search_path
            || describe.dml_parameter_oids != live.dml_parameter_oids
        {
            return Err(CassieError::Planner(
                "prepared DML target relation changed before authoritative Bind".to_owned(),
            ));
        }
        Ok(())
    }

    fn revalidate_live_dml_plan_key(
        &self,
        parsed: &crate::sql::ast::ParsedStatement,
        key: &PlanCacheKey,
        session: &CassieSession,
        controls: &QueryExecutionControls,
        parameter_type_oids: &[i32],
    ) -> Result<bool, CassieError> {
        controls.check_interruption()?;
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return Ok(false);
        }
        let live = match self.live_prepared_dml_target(parsed, session) {
            Ok(Some(live)) => live,
            Ok(None) | Err(_) => {
                return Err(CassieError::Planner(
                    "prepared DML target relation changed before authoritative Bind".to_owned(),
                ));
            }
        };
        let (target, identity, revision, catalog_epoch) = live;
        if key.dml_target.as_deref() != Some(target.as_str())
            || key.dml_target_identity != identity
            || key.dml_target_revision != revision
        {
            return Err(CassieError::Planner(
                "prepared DML target relation changed before authoritative Bind".to_owned(),
            ));
        }
        Ok(key.dml_catalog_epoch == catalog_epoch
            && key.database == session.database.clone()
            && key.search_path == session.search_path()
            && key.dml_parameter_oids == parameter_type_oids)
    }

    fn adaptive_config_hash(&self) -> u64 {
        let limits = self.runtime.limits();
        crate::runtime::stable_fingerprint(&(
            limits.adaptive_execution_enabled,
            limits.adaptive_min_cost_savings_bps,
            limits.adaptive_min_confidence_bps,
            limits.operator_feedback_enabled,
            limits.operator_switching_enabled.is_enabled(),
            limits.operator_switch_join_row_threshold,
        ))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn plan_cache_hit_for_diagnostics(
        &self,
        parsed: &crate::sql::ast::ParsedStatement,
        params: &[crate::types::Value],
        mode: ExecutionMode,
        database: Option<String>,
        search_path: &[String],
    ) -> bool {
        // This diagnostic reconstructs embedded input admission. Its existing
        // signature has neither client-declared wire OIDs nor a session user.
        let admitted = if params.is_empty() {
            None
        } else {
            if search_path.iter().any(|schema| schema == "$user") {
                return false;
            }
            let effective = super::query_parameters::effective_parameter_type_oids(params, &[]);
            let controls = self.runtime.query_controls(Instant::now());
            let scope = crate::catalog::FunctionInputScope {
                database: database.as_deref().unwrap_or(&self.default_database),
                search_path,
                user: "",
                enforce_database_scope: self.database_catalog_enforced(),
            };
            let Ok(admitted) = crate::sql::checked_parameter_types_in_scope(
                parsed,
                crate::sql::PrivateParameterTypeInput::Embedded {
                    effective: &effective,
                    values: params,
                },
                &self.catalog,
                &controls,
                Some(&scope),
            ) else {
                return false;
            };
            Some(admitted)
        };
        let key = self.plan_cache_key_from_fingerprint(
            crate::runtime::sql_fingerprint(parsed),
            admitted
                .as_ref()
                .map_or(&[], crate::sql::AdmittedParameterTypes::types),
            mode,
            database,
            search_path,
        );
        self.runtime.plan_cache_lookup(&key).is_some()
    }

    fn plan_cache_provenance(
        hit: crate::runtime::L1PlanHit,
    ) -> (
        Arc<crate::planner::physical::PhysicalPlan>,
        PlanCacheProvenance,
    ) {
        (
            hit.plan,
            PlanCacheProvenance::L1 {
                durable: hit.durable,
                candidate_expires_at_ms: hit.candidate_expires_at_ms,
            },
        )
    }

    pub(super) fn resolve_physical_plan(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        key: PlanCacheKey,
        session: Option<&CassieSession>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<
        (
            Arc<crate::planner::physical::PhysicalPlan>,
            PlanCacheProvenance,
        ),
        CassieError,
    > {
        self.resolve_physical_plan_with_parameter_oids(parsed, key, session, controls, &[])
    }

    pub(super) fn resolve_physical_plan_with_parameter_oids(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        key: PlanCacheKey,
        session: Option<&CassieSession>,
        controls: Option<&QueryExecutionControls>,
        parameter_type_oids: &[i32],
    ) -> Result<
        (
            Arc<crate::planner::physical::PhysicalPlan>,
            PlanCacheProvenance,
        ),
        CassieError,
    > {
        if key.dml_target.is_some() {
            if let (Some(session), Some(controls)) = (session, controls) {
                if !self.revalidate_live_dml_plan_key(
                    &parsed,
                    &key,
                    session,
                    controls,
                    parameter_type_oids,
                )? {
                    let plan = self.compile_physical_plan_with_parameter_oids(
                        parsed,
                        Some(session),
                        Some(controls),
                        parameter_type_oids,
                    )?;
                    self.runtime.plan_cache_store(key, plan.clone(), false);
                    return Ok((plan, PlanCacheProvenance::Compiled));
                }
            }
        }
        if let Some(hit) = self.runtime.plan_cache_lookup(&key) {
            return Ok(Self::plan_cache_provenance(hit));
        }

        if let Some(plan) = query_cache::lookup_plan(&self.midge, &self.runtime, &key)? {
            self.runtime.plan_cache_store(key, plan.clone(), true);
            return Ok((plan, PlanCacheProvenance::L2));
        }

        self.runtime.record_query_cache_compile_miss();
        let plan = self.compile_physical_plan_with_parameter_oids(
            parsed,
            session,
            controls,
            parameter_type_oids,
        )?;
        self.runtime.plan_cache_store(key, plan.clone(), false);
        Ok((plan, PlanCacheProvenance::Compiled))
    }

    pub(super) fn observe_query_plan_usage(
        &self,
        key: &PlanCacheKey,
        plan: &Arc<crate::planner::physical::PhysicalPlan>,
        provenance: &PlanCacheProvenance,
    ) -> Result<(), CassieError> {
        match provenance {
            PlanCacheProvenance::L2 | PlanCacheProvenance::L1 { durable: true, .. } => Ok(()),
            PlanCacheProvenance::L1 {
                durable: false,
                candidate_expires_at_ms,
            } => {
                let candidate_pending = candidate_expires_at_ms
                    .is_some_and(|expires_at_ms| current_time_millis() <= expires_at_ms);
                match query_cache::observe_non_durable_plan_usage(
                    &self.midge,
                    &self.runtime,
                    key,
                    plan,
                    candidate_pending,
                )? {
                    query_cache::NonDurablePlanOutcome::Durable => {
                        self.runtime.mark_plan_cache_entry_durable(key);
                    }
                    query_cache::NonDurablePlanOutcome::CandidatePending { ttl_seconds } => {
                        self.runtime
                            .mark_plan_cache_entry_candidate_pending(key, ttl_seconds);
                    }
                    query_cache::NonDurablePlanOutcome::Transient => {}
                }
                Ok(())
            }
            PlanCacheProvenance::Compiled => {
                match query_cache::observe_non_durable_plan_usage(
                    &self.midge,
                    &self.runtime,
                    key,
                    plan,
                    false,
                )? {
                    query_cache::NonDurablePlanOutcome::Durable => {
                        self.runtime.mark_plan_cache_entry_durable(key);
                    }
                    query_cache::NonDurablePlanOutcome::CandidatePending { ttl_seconds } => {
                        self.runtime
                            .mark_plan_cache_entry_candidate_pending(key, ttl_seconds);
                    }
                    query_cache::NonDurablePlanOutcome::Transient => {}
                }
                Ok(())
            }
        }
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn execute_sql(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
    ) -> Result<QueryResult, CassieError> {
        self.execute_sql_with_cancellation(session, sql, params, &QueryCancellationHandle::new())
    }

    /// Executes SQL with a caller-controlled cooperative cancellation handle.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, storage, execution, or cancellation fails.
    pub fn execute_sql_with_cancellation(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
        cancellation: &QueryCancellationHandle,
    ) -> Result<QueryResult, CassieError> {
        self.execute_sql_with_mode_and_cancellation(
            session,
            sql,
            params,
            ExecutionMode::SimpleQuery,
            cancellation.clone(),
        )
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn describe_sql(&self, sql: &str) -> Result<Vec<ColumnMeta>, CassieError> {
        self.check_storage_recovery_required()?;
        if let Some(error) = unsupported_sql_error(sql) {
            return Err(error);
        }

        self.runtime.record_sql_parse();
        let (parsed, sql_fingerprint) =
            self.parse_statement_with_fingerprint_for_session(None, sql)?;
        self.describe_parsed_statement(parsed, sql_fingerprint)
    }

    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    pub fn execute_sql_with_controls(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
        mode: ExecutionMode,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_sql_core(session, sql, params, mode, controls)
    }

    #[cfg(test)]
    pub(super) fn explain_sql_core(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
        controls: &QueryExecutionControls,
    ) -> Result<QueryExplainOutput, CassieError> {
        self.explain_sql_core_for_operation(session, sql, params, (controls, None))
    }

    pub(super) fn explain_sql_core_for_operation(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryExplainOutput, CassieError> {
        let (controls, authority) = scope;
        if session.user.is_empty() {
            return Err(CassieError::Unauthorized);
        }
        self.check_storage_recovery_required()?;
        self.ensure_session_database_access(session)?;

        if let Some(error) = unsupported_sql_error(sql) {
            if session.is_authenticated_read_only() {
                return Err(CassieError::InsufficientPrivilege);
            }
            return Err(error);
        }

        if controls.is_canceled() {
            return Err(CassieError::QueryCanceled);
        }
        if controls.is_timed_out() {
            return Err(CassieError::DeadlineExceeded);
        }

        let execution_session = session.with_statement_text(sql, controls)?;
        let session = &execution_session;
        self.runtime.record_sql_parse();
        let parsed = self.parse_statement_for_session(Some(session), sql)?;
        let explain = if matches!(parsed.statement, QueryStatement::Explain(_)) {
            parsed
        } else {
            self.runtime.record_sql_parse();
            self.parse_statement_for_session(Some(session), &format!("EXPLAIN {}", sql.trim()))?
        };

        self.ensure_statement_can_execute(session, &explain, controls)?;
        let QueryStatement::Explain(statement) = explain.statement else {
            return Err(CassieError::Execution(
                "expected explain statement after explain wrapping".to_string(),
            ));
        };

        self.explain_statement_output(
            session,
            *statement.statement,
            params,
            statement.analyze,
            (controls, authority),
        )
    }

    #[cfg(any(test, feature = "transport-test-hooks"))]
    pub(super) fn execute_sql_core(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
        mode: ExecutionMode,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_sql_core_for_operation(session, sql, params, mode, (controls, None))
    }

    pub(super) fn execute_sql_core_for_operation(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<crate::types::Value>,
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        let operation_session = session.with_operation_failure_authority(authority);
        let session = &operation_session;
        if session.user.is_empty() {
            return Err(CassieError::Unauthorized);
        }
        if let Some(result) = self.quarantined_sql_result(session, sql, controls) {
            return result;
        }
        self.ensure_session_database_access(session)?;

        if let Some(error) = unsupported_sql_error(sql) {
            if session.is_authenticated_read_only() {
                return Err(CassieError::InsufficientPrivilege);
            }
            return Err(error);
        }

        if controls.is_canceled() {
            return Err(CassieError::QueryCanceled);
        }
        if controls.is_timed_out() {
            return Err(CassieError::DeadlineExceeded);
        }

        let execution_session = session.with_statement_text(sql, controls)?;
        let session = &execution_session;
        self.runtime.record_sql_parse();
        let (parsed, sql_fingerprint) =
            self.parse_statement_with_fingerprint_for_session(Some(session), sql)?;
        self.execute_parsed_statement_with_view_rename_transaction(
            session,
            parsed,
            sql_fingerprint,
            params,
            mode,
            (controls, authority),
        )
    }

    pub(super) fn ensure_statement_can_execute(
        &self,
        session: &CassieSession,
        parsed: &crate::sql::ast::ParsedStatement,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.check_storage_statement_admission(&parsed.statement)?;
        if controls.is_canceled() {
            return Err(CassieError::QueryCanceled);
        }
        if controls.is_timed_out() {
            return Err(CassieError::DeadlineExceeded);
        }
        Self::ensure_transaction_recovery(session, parsed)?;
        session.authorize_statement(&parsed.statement)?;
        self.authorize_role_object_access(session, &parsed.statement)?;
        super::transaction_semantics::ensure_supported_transaction_semantics(
            self,
            session,
            &parsed.statement,
        )?;
        Ok(())
    }

    pub(super) fn query_cache_context_with_controls(
        &self,
        session: &CassieSession,
        parsed: &crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        params: &[crate::types::Value],
        parameter_context: (ExecutionMode, &[i32]),
        controls: &QueryExecutionControls,
    ) -> Result<QueryCacheContext, CassieError> {
        controls.check_interruption()?;
        let (mode, parameter_type_oids) = parameter_context;
        let is_select = self
            .runtime
            .statement_cacheable(sql_fingerprint, &parsed.raw_sql, || {
                Self::is_query_cacheable(&parsed.statement)
            });
        // Existing compiled-plan inputs remain separate from the admitted SQL result key.
        let is_prepared_dml = mode == ExecutionMode::ExtendedQuery
            && Self::is_prepared_dml_statement(&parsed.statement);
        let cache_key = if is_select {
            Some(self.plan_cache_key_from_fingerprint(
                sql_fingerprint,
                parameter_type_oids,
                mode,
                session.database.clone(),
                &session.search_path(),
            ))
        } else if is_prepared_dml {
            self.dml_plan_cache_key_from_fingerprint(
                parsed,
                sql_fingerprint,
                parameter_type_oids,
                session.database.clone(),
                &session.search_path(),
                session,
            )
        } else {
            None
        };
        let (exec_cache_key, key_memory) =
            if is_select && self.runtime.execution_result_cache_enabled() {
                match self.admitted_execution_result_cache_key(
                    session,
                    super::query_parameters::parameter_cache_fingerprint(
                        sql_fingerprint,
                        parameter_type_oids,
                    ),
                    params,
                    mode,
                    controls,
                ) {
                    Ok((key, memory)) => (Some(key), Some(memory)),
                    Err(CassieError::ResourceLimit(_)) => {
                        self.runtime
                            .record_execution_result_cache_bypass("memory_budget");
                        (None, None)
                    }
                    Err(error) => return Err(error),
                }
            } else {
                (None, None)
            };
        let context = QueryCacheContext {
            is_select,
            cache_key,
            exec_cache_key,
            _key_memory: key_memory,
        };
        controls.check_interruption()?;
        Ok(context)
    }

    pub(super) fn try_execution_result_cache(
        &self,
        cache_context: &QueryCacheContext,
        controls: &QueryExecutionControls,
    ) -> Result<Option<QueryResult>, CassieError> {
        let Some(exec_cache_key) = cache_context.exec_cache_key.as_ref() else {
            return Ok(None);
        };
        self.runtime
            .execution_result_cache_lookup_with_controls(exec_cache_key, controls)
    }

    pub(super) fn execution_result_cache_bypass_reason(
        &self,
        session: &CassieSession,
        physical: &crate::planner::physical::PhysicalPlan,
    ) -> Option<&'static str> {
        if !self.runtime.execution_result_cache_enabled() {
            return Some("disabled");
        }
        if session.read_transaction_is_active() {
            return Some("active_transaction");
        }
        if crate::executor::plan_uses_virtual_catalog_including_views(
            &physical.logical,
            &self.catalog,
        ) {
            return Some("virtual_catalog");
        }
        if crate::executor::plan_uses_volatile_builtin_including_views(
            &physical.logical,
            &self.catalog,
        ) {
            return Some("volatile_builtin");
        }
        if crate::executor::plan_uses_clock_dependent_builtin_including_views(
            &physical.logical,
            &self.catalog,
        ) {
            return Some("clock_dependent_builtin");
        }
        if ["set_config", "pg_catalog.set_config"].iter().any(|name| {
            crate::executor::plan_uses_function_including_views(
                &physical.logical,
                name,
                &self.catalog,
            )
        }) {
            return Some("session_mutating_function");
        }
        if ["current_query", "pg_catalog.current_query"]
            .iter()
            .any(|name| {
                crate::executor::plan_uses_function_including_views(
                    &physical.logical,
                    name,
                    &self.catalog,
                )
            })
        {
            return Some("statement_text_function");
        }
        if crate::executor::plan_uses_function_including_views(
            &physical.logical,
            "pg_backend_pid",
            &self.catalog,
        ) {
            return Some("connection_dependent_function");
        }
        if crate::sql::functions::SEQUENCE_FUNCTION_NAMES
            .iter()
            .any(|name| {
                crate::executor::plan_uses_function_including_views(
                    &physical.logical,
                    name,
                    &self.catalog,
                )
            })
        {
            return Some("sequence_function");
        }
        let has_non_immutable = self.catalog.list_functions().iter().any(|metadata| {
            metadata.volatility != crate::catalog::Volatility::Immutable
                && crate::executor::plan_uses_function_including_views(
                    &physical.logical,
                    &metadata.name,
                    &self.catalog,
                )
        });
        if has_non_immutable {
            return Some("non_immutable_function");
        }
        None
    }

    pub(super) fn resolve_statement_plan(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        cache_context: &QueryCacheContext,
        session: &CassieSession,
        controls: &QueryExecutionControls,
        parameter_type_oids: &[i32],
    ) -> Result<
        (
            Arc<crate::planner::physical::PhysicalPlan>,
            PlanCacheProvenance,
        ),
        CassieError,
    > {
        if let Some(key) = cache_context.cache_key.clone() {
            if parameter_type_oids.is_empty() {
                return self.resolve_physical_plan(parsed, key, Some(session), Some(controls));
            }
            return self.resolve_physical_plan_with_parameter_oids(
                parsed,
                key,
                Some(session),
                Some(controls),
                parameter_type_oids,
            );
        }
        Ok((
            self.compile_physical_plan_with_parameter_oids(
                parsed,
                Some(session),
                Some(controls),
                parameter_type_oids,
            )?,
            PlanCacheProvenance::Compiled,
        ))
    }

    pub(super) fn record_select_plan_decision(
        &self,
        is_select: bool,
        physical: &crate::planner::physical::PhysicalPlan,
    ) {
        if is_select {
            self.runtime
                .record_adaptive_plan_decision(&physical.adaptive_plan);
        }
    }

    pub(super) fn capture_query_feedback(
        &self,
        is_select: bool,
        database: Option<&str>,
        search_path: &[String],
        physical: &crate::planner::physical::PhysicalPlan,
        controls: &QueryExecutionControls,
    ) -> QueryFeedbackCapture {
        let keys = is_select.then(|| {
            let keys = self.feedback_keys_for_plan(database, search_path, physical);
            self.observe_feedback_lookup(&keys);
            keys
        });
        QueryFeedbackCapture {
            keys,
            window: super::query_metrics::StatementWindow::open(controls),
            started_at: Instant::now(),
        }
    }

    #[cfg(test)]
    pub(super) fn execute_physical_statement(
        &self,
        session: &CassieSession,
        physical: &Arc<crate::planner::physical::PhysicalPlan>,
        params: Vec<crate::types::Value>,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_physical_statement_with_parameter_oids(
            session,
            physical,
            params,
            &[],
            controls,
        )
    }

    #[cfg(test)]
    pub(super) fn execute_physical_statement_with_parameter_oids(
        &self,
        session: &CassieSession,
        physical: &Arc<crate::planner::physical::PhysicalPlan>,
        params: Vec<crate::types::Value>,
        parameter_type_oids: &[i32],
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_physical_statement_with_parameter_oids_for_operation(
            session,
            physical,
            params,
            parameter_type_oids,
            (controls, None),
        )
    }

    /// Records the statement's own work. `spilled` is whether it took its spill path.
    pub(super) fn record_query_feedback(
        &self,
        capture: QueryFeedbackCapture,
        controls: &QueryExecutionControls,
        execution: Result<usize, &CassieError>,
        spilled: bool,
    ) {
        let Some(keys) = capture.keys else {
            return;
        };
        let elapsed_ms = capture
            .started_at
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);
        let observation = capture
            .window
            .close(controls, spilled)
            .to_observation(execution, elapsed_ms);
        self.record_feedback_for_keys(keys, &observation);
    }

    pub(super) fn validate_result_limit(
        result: &QueryResult,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if result.row_count() <= controls.max_result_rows {
            return Ok(());
        }
        Err(CassieError::ResourceLimit(format!(
            "query result row limit exceeded: {} > {}",
            result.row_count(),
            controls.max_result_rows
        )))
    }

    pub(super) fn store_execution_result(
        &self,
        cache_context: &QueryCacheContext,
        result: &QueryResult,
    ) {
        if let Some(exec_cache_key) = cache_context.exec_cache_key.as_ref() {
            #[cfg(test)]
            volatile_cache_tests::before_execution_result_cache_store();
            self.runtime
                .execution_result_cache_store(exec_cache_key, result.clone());
        }
    }
}

#[cfg(test)]
#[path = "query_cache_semantics_tests.rs"]
mod cache_semantics_tests;

#[cfg(test)]
#[path = "query_cte_cache_semantics_tests.rs"]
mod cte_cache_semantics_tests;

#[cfg(test)]
#[path = "query_join_cost_cache_tests.rs"]
mod join_cost_cache_tests;

#[cfg(test)]
#[path = "query_parameter_cache_tests.rs"]
mod parameter_cache_tests;

#[cfg(test)]
#[path = "query_text_tests.rs"]
mod text_tests;

#[cfg(test)]
#[path = "query_test_fixture.rs"]
mod query_test_fixture;

#[cfg(test)]
#[path = "query_datum_tests.rs"]
mod datum_tests;

#[cfg(test)]
#[path = "query_volatile_cache_tests.rs"]
mod volatile_cache_tests;

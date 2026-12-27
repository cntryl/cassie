//! Bound query execution; wire output is validated before cache hits or writes.

use super::{Cassie, CassieSession, QueryStatement, Value};
use crate::app::session::PublicationFenceScope;
use crate::app::transport::portal::copy_out;
use crate::app::transport::portal::sorted::{self, PreparedPortalOutput, SortSpillOffer};
use crate::app::StatementReadControls;
use cassie_runtime::cache::{ExecutionMode, ResultVersion};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

pub(super) enum WireOutput<'a> {
    Sort(SortSpillOffer),
    Copy(&'a mut copy_out::Sink<'a>),
}

type OutputScope<'a, 'output> = (
    &'a QueryExecutionControls,
    Option<&'a super::FailureAuthority>,
    Option<WireOutput<'output>>,
);

struct BoundPlan {
    physical: std::sync::Arc<crate::planner::physical::PhysicalPlan>,
    provenance: super::PlanCacheProvenance,
    cache_context: super::query::QueryCacheContext,
    output_columns: Option<Vec<cassie_runtime::ColumnMeta>>,
}

/// Execution mode and the session fence a statement holds while it is admitted.
struct StatementAdmission<'a> {
    mode: ExecutionMode,
    fence: &'a mut PublicationFenceScope,
}

impl Cassie {
    pub(crate) fn execute_parsed_statement_core_for_operation(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        params: Vec<crate::types::Value>,
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        self.execute_parsed_statement_core_with_parameter_oids_for_operation(
            session,
            parsed,
            sql_fingerprint,
            (params, &[]),
            mode,
            scope,
        )
    }

    #[cfg(test)]
    pub(crate) fn execute_parsed_statement_core_with_parameter_oids(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<crate::types::Value>, &[i32]),
        mode: ExecutionMode,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_parsed_statement_core_with_parameter_oids_for_operation(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            mode,
            (controls, None),
        )
    }

    fn execute_parsed_statement_core_with_parameter_oids_for_operation(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<crate::types::Value>, &[i32]),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        let operation_session = session.with_operation_failure_authority(authority);
        let session = &operation_session;
        if let Some(result) =
            self.early_statement_result(session, &parsed, mode, (controls, authority))
        {
            return result;
        }
        let _table_locks = self.lock_written_tables(session, &parsed.statement, controls)?;
        let (_command_catalog, command_controls) =
            self.prepare_command_catalog_scope(session, &parsed, controls)?;
        let controls = &command_controls;
        self.execute_bound_statement_for_operation(
            session,
            parsed,
            sql_fingerprint,
            (parameters.0, parameters.1, false),
            mode,
            (controls, authority),
        )
    }

    #[cfg(test)]
    pub(super) fn execute_pgwire_statement_core(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: ExecutionMode,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_pgwire_statement_core_for_operation(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            mode,
            (controls, None),
        )
    }

    #[cfg(test)]
    pub(super) fn execute_pgwire_statement_core_for_operation(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        self.execute_pgwire_statement_with_spill_offer(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            mode,
            (scope.0, scope.1, None),
        )?
        .fitted()
    }

    pub(super) fn execute_pgwire_statement_with_spill_offer(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: ExecutionMode,
        scope: OutputScope<'_, '_>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let (controls, authority, offer) = scope;
        let wire_output = !matches!(offer, Some(WireOutput::Copy(_)));
        let operation_session = session.with_operation_failure_authority(authority);
        let session = &operation_session;
        if let Some(result) =
            self.early_statement_result(session, &parsed, mode, (controls, authority))
        {
            return result.map(PreparedPortalOutput::Fitted);
        }
        let _table_locks = self.lock_written_tables(session, &parsed.statement, controls)?;
        let (_command_catalog, command_controls) =
            self.prepare_command_catalog_scope(session, &parsed, controls)?;
        let controls = &command_controls;
        if session.is_statement_transaction()
            && super::query_implicit_ddl::serialized_wire_ddl(&parsed.statement)
        {
            let statement = parsed.statement.clone();
            return self
                .with_temporary_tables(session, &statement, || {
                    self.execute_serialized_implicit_ddl_for_operation(
                        session,
                        parsed,
                        sql_fingerprint,
                        (parameters.0, parameters.1, true),
                        mode,
                        (controls, authority),
                    )
                })
                .map(PreparedPortalOutput::Fitted);
        }
        self.execute_bound_statement_with_spill_offer(
            session,
            parsed,
            sql_fingerprint,
            (parameters.0, parameters.1, wire_output),
            mode,
            (controls, authority, offer),
        )
    }

    pub(super) fn execute_bound_statement_for_operation(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        self.execute_bound_statement_with_spill_offer(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            mode,
            (scope.0, scope.1, None),
        )?
        .fitted()
    }

    fn execute_bound_statement_with_spill_offer(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: OutputScope<'_, '_>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let statement = parsed.statement.clone();
        self.with_temporary_tables(session, &statement, || {
            self.execute_bound_statement_in_session(
                session,
                parsed,
                sql_fingerprint,
                parameters,
                mode,
                scope,
            )
        })
    }

    fn execute_bound_statement_in_session(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: OutputScope<'_, '_>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let (controls, authority, offer) = scope;
        let operation_session = session.with_operation_failure_authority(authority);
        let session = &operation_session;
        if let Some(result) =
            self.quarantined_statement_result(session, &parsed.statement, controls)
        {
            return result.map(PreparedPortalOutput::Fitted);
        }
        // Every statement enters here, including CTAS, which returns before the
        // bound-statement path below.
        session.note_statement_projection_effect(&parsed.statement)?;
        if let QueryStatement::CreateTable(statement) = &parsed.statement {
            if statement.as_query.is_some() {
                self.ensure_session_database_access(session)?;
                self.ensure_statement_can_execute(session, &parsed, controls)?;
                super::query_parameters::require_parameter_values(&parsed, parameters.0.len())?;
                if session.is_transaction_active()
                    && !matches!(&parsed.statement, QueryStatement::Transaction(_))
                {
                    session.prune_transaction_sequence_cursors(controls)?;
                }
                Self::mark_statement_transaction_query(session, &parsed.statement);
                return self
                    .execute_create_table_as_for_operation(
                        session,
                        statement,
                        &parsed.raw_sql,
                        parameters,
                        mode,
                        (controls, authority),
                    )
                    .map(PreparedPortalOutput::Fitted);
            }
        }
        if matches!(&parsed.statement, QueryStatement::Transaction(_)) {
            return self.execute_bound_statement_inner(
                session,
                parsed,
                sql_fingerprint,
                parameters,
                StatementAdmission {
                    mode,
                    fence: &mut PublicationFenceScope::none(),
                },
                (controls, authority, None),
            );
        }

        self.prepare_transaction_read_view(session, &parsed, controls)?;
        if session.is_statement_transaction()
            && matches!(parsed.statement, QueryStatement::CreateTable(_))
        {
            return self
                .execute_serialized_implicit_ddl_for_operation(
                    session,
                    parsed,
                    sql_fingerprint,
                    parameters,
                    mode,
                    (controls, authority),
                )
                .map(PreparedPortalOutput::Fitted);
        }
        let _statement = self.publication_intent.enter_statement(controls)?;
        let row_ctes = match &parsed.statement {
            QueryStatement::Insert(statement) => Some(&statement.ctes),
            QueryStatement::Update(statement) => Some(&statement.ctes),
            QueryStatement::Delete(statement) => Some(&statement.ctes),
            QueryStatement::Merge(statement) => Some(&statement.ctes),
            _ => None,
        };
        let direct_row_statement = row_ctes.is_some_and(|ctes| {
            !ctes
                .iter()
                .any(crate::sql::binder::cte_bodies::cte_is_modifying)
        });
        let _publication_read = super::publication_intent::StatementCatalogReadScope::enter(
            &self.catalog_publication,
            direct_row_statement,
            controls,
        )?;
        self.execute_bound_catalog_with_spill_offer(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            mode,
            ((controls, authority, offer), false),
        )
    }

    /// The caller holds the publication read or write guard for this statement.
    pub(super) fn execute_bound_catalog_scoped_for_operation(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (
            &QueryExecutionControls,
            Option<&super::FailureAuthority>,
            bool,
        ),
    ) -> Result<QueryResult, CassieError> {
        self.execute_bound_catalog_with_spill_offer(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            mode,
            ((scope.0, scope.1, None), scope.2),
        )?
        .fitted()
    }

    fn execute_bound_catalog_with_spill_offer(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        (scope, guarded_table): (OutputScope<'_, '_>, bool),
    ) -> Result<PreparedPortalOutput, CassieError> {
        let (controls, authority, offer) = scope;
        let database = session.current_database().unwrap_or(&self.default_database);
        let transaction_active = session.is_transaction_active();
        let catalog_statement =
            parsed.statement.family() != crate::sql::ast::StatementFamily::Runtime;
        // The caller holds the global publication guard; the session fence
        // follows it. Catalog statements keep the fence through execution so a
        // same-session reader never sees staged storage without its catalog
        // publication; readers drop it once their statement view is captured.
        let mut fence = session.enter_publication_fence(controls, catalog_statement)?;
        if catalog_statement {
            session.check_repeatable_catalog_write(
                &self.publication_catalog,
                database,
                controls,
            )?;
        }
        // A staged identity restart publishes with the transaction's catalog
        // state, so COMMIT applies its storage overlay with the truncated rows.
        if transaction_active
            && matches!(&parsed.statement, QueryStatement::Truncate(truncate) if truncate.restart_identity)
            && session.transaction_catalog_overlay().is_none()
        {
            session.begin_transaction_catalog_overlay(
                &self.publication_catalog,
                database,
                false,
                controls,
            )?;
        }
        let descriptor_owner = if catalog_statement {
            None
        } else {
            session.command_descriptor_snapshot(&self.publication_catalog, controls)?
        };
        let catalog = if let Some(owner) = &descriptor_owner {
            owner.catalog().clone()
        } else if transaction_active {
            if catalog_statement && session.transaction_catalog_overlay().is_none() {
                session.begin_transaction_catalog_overlay(
                    &self.publication_catalog,
                    database,
                    guarded_table,
                    controls,
                )?
            } else {
                session
                    .transaction_catalog_overlay()
                    .unwrap_or_else(|| self.publication_catalog.clone())
            }
        } else {
            self.publication_catalog.clone()
        };
        if transaction_active {
            let untracked = match &parsed.statement {
                QueryStatement::CreateTable(table) => {
                    // A temporary table keeps what it copied when its source changes.
                    table.temporary.is_none() && (table.as_query.is_some() || table.like.is_some())
                }
                QueryStatement::DropTable(_)
                | QueryStatement::CreateIndex(_)
                | QueryStatement::DropIndex(_)
                | QueryStatement::CommentOn(_)
                | QueryStatement::CreateSchema(_)
                | QueryStatement::DropSchema(_) => false,
                QueryStatement::AlterTable(alter) => {
                    !alter_table_effects_are_tracked(&alter.operation)
                }
                // A staged range deletion could erase rows inserted by the
                // transaction whose catalog changes we would rebase over.
                QueryStatement::Truncate(_) => true,
                _ => catalog_statement,
            };
            if untracked {
                session.mark_untracked_ddl_dependencies();
            }
            if untracked && !changes_only_definitions(&parsed.statement) {
                session.mark_row_dependent_ddl();
            }
        }
        let mut scoped_cassie = self.clone();
        scoped_cassie.metadata_write_catalog = session
            .transaction_catalog_overlay()
            .unwrap_or_else(|| self.publication_catalog.clone());
        scoped_cassie.catalog_owner.clone_from(&descriptor_owner);
        scoped_cassie.catalog = catalog;
        let _storage_scope = if transaction_active {
            Some(self.midge.enter_transactional_ddl_scope(
                database,
                session.transaction_storage_overlay()?,
                catalog_statement,
            )?)
        } else {
            None
        };

        scoped_cassie.execute_bound_statement_inner(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            StatementAdmission {
                mode,
                fence: &mut fence,
            },
            (controls, authority, offer),
        )
    }

    fn execute_bound_statement_inner(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        admission: StatementAdmission<'_>,
        scope: OutputScope<'_, '_>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let StatementAdmission { mode, fence } = admission;
        let (controls, authority, offer) = scope;
        // A new top-level statement never borrows an enclosing read authority.
        // This also protects early transaction/EXPLAIN returns and fresh gated
        // commit validation when embedded execution is nested on one thread.
        let _entry_read_scope = crate::app::StatementReadScope::enter(None);
        let _entry_overlay_scope = super::SessionReadScope::enter(None);
        let _publication_controls =
            crate::midge::adapter::PublicationControlScope::enter(Some(controls));
        self.ensure_session_database_access(session)?;
        self.ensure_statement_can_execute(session, &parsed, controls)?;
        super::query_parameters::require_parameter_values(&parsed, parameters.0.len())?;
        if session.is_transaction_active()
            && !matches!(&parsed.statement, QueryStatement::Transaction(_))
        {
            session.prune_transaction_sequence_cursors(controls)?;
        }
        if let QueryStatement::AlterTable(statement) = &parsed.statement {
            if statement.if_exists && !self.catalog.relation_exists(statement.table.as_str()) {
                let mut result = QueryResult::try_builder(controls)?;
                result.try_set_command(statement.command_tag())?;
                return result.finish().map(PreparedPortalOutput::Fitted);
            }
        }
        Self::mark_statement_transaction_query(session, &parsed.statement);
        if let QueryStatement::SessionObject(statement) = &parsed.statement {
            let call = super::session_objects::SessionObjectCall {
                controls,
                authority,
                mode,
                wire_output: parameters.2,
                values: &parameters.0,
                value_types: parameters.1,
            };
            return self
                .execute_session_object(session, statement, &parsed.raw_sql, call)
                .map(PreparedPortalOutput::Fitted);
        }
        self.execute_bound_query(
            session,
            parsed,
            sql_fingerprint,
            parameters,
            StatementAdmission { mode, fence },
            (controls, authority, offer),
        )
    }

    /// Plans and runs one admitted statement inside the caller's read scopes.
    fn execute_bound_query(
        &self,
        session: &CassieSession,
        mut parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        admission: StatementAdmission<'_>,
        scope: OutputScope<'_, '_>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let StatementAdmission { mode, fence } = admission;
        let (controls, authority, offer) = scope;
        let (mut params, declared_oids, wire_output) = parameters;
        let (parameter_types, bound_parameters) =
            super::query_parameters::prepare_bound_parameters(
                self,
                session,
                &mut parsed,
                &mut params,
                declared_oids,
                sql_fingerprint,
                controls,
            )?;
        let parameter_type_oids = parameter_types.types();
        // Only a parsed refresh needs the text scan for CONCURRENTLY.
        if matches!(parsed.statement, QueryStatement::RefreshMaterializedView(_))
            && crate::sql::parser::is_concurrent_materialized_view_refresh(&parsed.raw_sql)
        {
            return self
                .execute_concurrent_materialized_view_refresh(session, parsed, controls)
                .map(PreparedPortalOutput::Fitted);
        }
        if let QueryStatement::Explain(statement) = &parsed.statement {
            return self
                .execute_bound_explain(
                    session,
                    statement,
                    params,
                    parameter_type_oids,
                    (controls, authority),
                )
                .map(PreparedPortalOutput::Fitted);
        }
        if let QueryStatement::Transaction(statement) = &parsed.statement {
            return self
                .execute_bound_transaction(session, statement, controls, authority)
                .map(PreparedPortalOutput::Fitted);
        }

        let mut cache_context = self.query_cache_context_with_controls(
            session,
            &parsed,
            sql_fingerprint,
            &params,
            (mode, parameter_type_oids),
            controls,
        )?;
        Self::disable_query_cache_for_bound_execution(
            session,
            bound_parameters,
            &mut cache_context,
        );
        if let Some(key) = cache_context.exec_cache_key.as_mut() {
            key.wire_output = wire_output;
        }
        let (physical, provenance) = self.resolve_statement_plan(
            parsed,
            &cache_context,
            session,
            controls,
            parameter_type_oids,
        )?;
        let mut output_columns = self.validated_statement_output_columns(
            session,
            &physical,
            (parameter_type_oids, declared_oids, wire_output),
            controls,
        )?;
        if !wire_output && parameter_types.is_admitted() && !parameter_type_oids.is_empty() {
            output_columns =
                Some(self.columns_for_plan(&physical.logical, Some(session), parameter_type_oids));
        }
        self.record_select_plan_decision(cache_context.is_select, &physical);

        let statement_controls =
            self.capture_bound_statement_read(session, &physical.logical, controls)?;
        fence.release_after_capture();
        let controls = &statement_controls;
        let (_read_scope, _overlay_scope) =
            Self::enter_bound_statement_read(&mut cache_context, controls);
        self.execute_bound_result(
            session,
            BoundPlan {
                physical,
                provenance,
                cache_context,
                output_columns,
            },
            (params, parameter_type_oids),
            (controls, authority, offer),
        )
    }

    fn execute_bound_result(
        &self,
        session: &CassieSession,
        plan: BoundPlan,
        parameters: (Vec<Value>, &[i32]),
        scope: OutputScope<'_, '_>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let BoundPlan {
            physical,
            provenance,
            mut cache_context,
            mut output_columns,
        } = plan;
        let (controls, authority, offer) = scope;
        let offer = match offer {
            Some(WireOutput::Copy(sink)) => {
                if let Some(rows) = copy_out::stream(self, session, &physical, controls, sink)? {
                    if let Some(key) = cache_context.cache_key.as_ref() {
                        self.observe_query_plan_usage(key, &physical, &provenance)?;
                    }
                    return Ok(PreparedPortalOutput::Streamed(rows));
                }
                None
            }
            other => other,
        };
        let sharing = self.execution_result_sharing(session, &physical, &parameters.0);
        let result_cache_bypass = sharing.bypass_reason();
        if let Some(key) = cache_context.exec_cache_key.as_mut() {
            key.version = sharing.version(controls, key.version);
        }
        if let Some(reason) = result_cache_bypass {
            self.runtime.record_execution_result_cache_bypass(reason);
        } else if let Some(mut cached) =
            self.try_execution_result_cache(&cache_context, controls)?
        {
            if let Some(key) = cache_context.cache_key.as_ref() {
                self.observe_query_plan_usage(key, &physical, &provenance)?;
            }
            if let Some(columns) = output_columns {
                cached = cached.try_with_columns(controls, &columns)?;
            }
            return Ok(PreparedPortalOutput::Fitted(cached));
        }

        controls.check_interruption()?;

        let offer = offer.filter(|offer| {
            output_columns
                .as_ref()
                .is_some_and(|columns| columns.len() == 2)
                && sorted::eligible(self, session, &physical, controls, offer)
        });
        let execution = self.execute_bound_plan_with_feedback(
            session,
            &physical,
            parameters,
            cache_context.is_select,
            (controls, authority, offer),
            &mut output_columns,
        )?;
        let PreparedPortalOutput::Fitted(mut result) = execution else {
            if let Some(key) = cache_context.cache_key.as_ref() {
                self.observe_query_plan_usage(key, &physical, &provenance)?;
            }
            return Ok(execution);
        };
        let stored = stored_by_now(session, &physical.logical);
        #[cfg(any(test, feature = "transport-test-hooks"))]
        let hooked = stored.then(|| {
            use super::publication_hooks::{reach, PublicationPoint};
            reach(self, PublicationPoint::After, controls)
        });
        #[cfg(any(test, feature = "transport-test-hooks"))]
        let controls = hooked.as_ref().unwrap_or(controls);
        if let Some(columns) = output_columns {
            result = if stored {
                result.try_with_columns(&controls.after_publication(), &columns)?
            } else {
                result.try_with_columns(controls, &columns)?
            };
        }

        Self::validate_result_limit(&result, controls)?;

        if result_cache_bypass.is_none() {
            self.store_execution_result(&cache_context, &result);
        }

        if let Some(key) = cache_context.cache_key.as_ref() {
            let observed = self.observe_query_plan_usage(key, &physical, &provenance);
            // Saving the plan must not fail a statement that stored its change.
            if !stored {
                observed?;
            }
        }

        Ok(PreparedPortalOutput::Fitted(result))
    }

    fn execute_concurrent_materialized_view_refresh(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        let binding_context = self.binding_context_for_session(Some(session));
        let bound = crate::sql::binder::bind_with_context(parsed, &self.catalog, &binding_context)?;
        let QueryStatement::RefreshMaterializedView(statement) = bound.statement.statement else {
            return Err(CassieError::Execution(
                "expected concurrent materialized-view refresh after binding".to_string(),
            ));
        };
        let user_functions = self.user_functions_for_session(Some(session));
        let result = crate::executor::refresh_materialized_view_concurrently_external(
            self,
            session,
            &statement,
            &user_functions,
            controls,
        )?;
        let _completion = crate::midge::adapter::PublicationControlScope::terminal_completion();
        self.bump_schema_epoch_and_invalidate_query_cache()?;
        Ok(result)
    }

    fn execute_bound_explain(
        &self,
        session: &CassieSession,
        statement: &crate::sql::ast::ExplainStatement,
        params: Vec<Value>,
        parameter_type_oids: &[i32],
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        self.explain_statement(
            session,
            statement.statement.as_ref().clone(),
            (params, parameter_type_oids),
            statement.analyze,
            scope,
        )
    }

    fn execute_bound_transaction(
        &self,
        session: &CassieSession,
        statement: &crate::sql::ast::TransactionStatement,
        controls: &QueryExecutionControls,
        authority: Option<&super::FailureAuthority>,
    ) -> Result<QueryResult, CassieError> {
        if authority.is_some() {
            self.execute_transaction_statement_for_operation(
                session, statement, controls, authority,
            )
        } else {
            self.execute_transaction_statement(session, statement, controls)
        }
    }

    fn disable_query_cache_for_bound_execution(
        session: &CassieSession,
        bound_parameters: bool,
        cache_context: &mut super::query::QueryCacheContext,
    ) {
        let preserve_prepared_dml_key = cache_context
            .cache_key
            .as_ref()
            .is_some_and(|key| key.dml.is_some());
        if session.transaction_catalog_overlay().is_some()
            || (bound_parameters && !preserve_prepared_dml_key)
        {
            cache_context.cache_key = None;
        }
    }

    fn mark_statement_transaction_query(session: &CassieSession, statement: &QueryStatement) {
        if !matches!(
            statement,
            QueryStatement::Set(_) | QueryStatement::Show(_) | QueryStatement::Transaction(_)
        ) {
            session.mark_transaction_query();
        }
    }

    fn execute_bound_plan_with_feedback(
        &self,
        session: &CassieSession,
        physical: &std::sync::Arc<crate::planner::physical::PhysicalPlan>,
        parameters: (Vec<Value>, &[i32]),
        is_select: bool,
        scope: OutputScope<'_, '_>,
        columns: &mut Option<Vec<cassie_runtime::ColumnMeta>>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let (controls, authority, offer) = scope;
        let offer = match offer {
            Some(WireOutput::Sort(offer)) => Some(offer),
            _ => None,
        };
        let feedback = self.capture_query_feedback(
            is_select,
            session.database.as_deref(),
            &session.search_path(),
            physical,
            controls,
        );
        let fitting = || {
            self.run_physical_statement_for_operation(
                session,
                physical,
                parameters.0,
                parameters.1,
                (controls, authority),
            )
        };
        let fitting = || {
            if offer.is_some() {
                sorted::fitting_attempt(controls, physical.logical.order.len() == 2, fitting)
            } else {
                fitting()
            }
        };
        #[cfg(any(test, feature = "transport-test-hooks"))]
        let fit = super::transport::portal::test_hooks::with_pressure(self, fitting);
        #[cfg(not(any(test, feature = "transport-test-hooks")))]
        let fit = fitting();
        let execution = match (fit, offer) {
            (Ok(result), _) => Ok(PreparedPortalOutput::Fitted(result)),
            (Err(error @ crate::executor::QueryError::SortRunWorkspaceRefused(_)), Some(offer)) => {
                let retry = || {
                    controls.check_interruption()?;
                    if !sorted::matches_pinned_source(self, physical)? {
                        return Err(CassieError::from(error));
                    }
                    #[cfg(any(test, feature = "transport-test-hooks"))]
                    super::transport::portal::test_hooks::after_fitting_refusal(self);
                    sorted::stage(
                        self,
                        session,
                        physical,
                        controls,
                        columns.take().expect("validated wire output"),
                        offer,
                    )
                    .map(PreparedPortalOutput::Spilled)
                };
                retry()
            }
            (Err(error), _) => Err(CassieError::from(error)),
        };
        self.record_query_feedback(
            feedback,
            controls,
            execution.as_ref().map(PreparedPortalOutput::row_count),
            matches!(execution, Ok(PreparedPortalOutput::Spilled(_))),
        );
        execution
    }

    fn enter_bound_statement_read(
        cache_context: &mut super::query::QueryCacheContext,
        controls: &QueryExecutionControls,
    ) -> (crate::app::StatementReadScope, super::SessionReadScope) {
        if let (Some(key), Some(owner)) = (
            cache_context.exec_cache_key.as_mut(),
            controls.statement_read(),
        ) {
            key.version = ResultVersion::Database(owner.data_epoch());
        }
        let read_scope = crate::app::StatementReadScope::enter(controls.statement_read());

        let overlay_scope = super::SessionReadScope::enter(
            controls.statement_read().and_then(|owner| owner.overlay()),
        );

        #[cfg(test)]
        super::statement_read_tests::after_statement_view_capture();

        (read_scope, overlay_scope)
    }

    fn capture_bound_statement_read(
        &self,
        session: &CassieSession,
        plan: &crate::planner::logical::LogicalPlan,
        controls: &QueryExecutionControls,
    ) -> Result<QueryExecutionControls, CassieError> {
        #[cfg(test)]
        super::statement_read_tests::before_statement_view_capture();
        let database = session
            .database
            .as_deref()
            .unwrap_or(&self.default_database);
        let matching = controls.statement_read().filter(|owner| {
            owner.matches(&self.midge, database)
                && owner
                    .overlay()
                    .is_some_and(|overlay| overlay.matches_session(session))
        });
        let owner = if plan.command.is_some() {
            matching.cloned()
        } else if crate::executor::plan_needs_statement_data(plan) {
            Some(if let Some(owner) = matching {
                std::sync::Arc::clone(owner)
            } else {
                session.capture_statement_read(&self.midge, database, controls)?
            })
        } else {
            None
        };
        // The actual command entry cleared enclosing controls. A matching
        // explicit Bind owner is preserved; other commands capture afresh.
        Ok(controls.with_statement_read(owner))
    }

    fn validated_statement_output_columns(
        &self,
        session: &CassieSession,
        physical: &crate::planner::physical::PhysicalPlan,
        wire: (&[i32], &[i32], bool),
        controls: &QueryExecutionControls,
    ) -> Result<Option<Vec<cassie_runtime::ColumnMeta>>, CassieError> {
        let (parameter_type_oids, declared_oids, wire_output) = wire;
        if !parameter_type_oids.is_empty() {
            super::query_parameters::validate_plan_parameters(
                &physical.logical,
                &self.catalog,
                &self.binding_context_for_session(Some(session)),
                parameter_type_oids,
            )?;
        }
        self.bound_statement_output_columns(physical, session, declared_oids, controls, wire_output)
    }
}

/// Whether an untracked statement stages definitions, and rows only of the
/// tables it defines. `TRUNCATE` and the refresh commands instead replace data
/// that a concurrent write also maintains.
fn changes_only_definitions(statement: &QueryStatement) -> bool {
    matches!(
        statement,
        QueryStatement::CreateTable(_)
            | QueryStatement::AlterTable(_)
            | QueryStatement::AlterIndex(_)
            | QueryStatement::AlterSchema(_)
            | QueryStatement::Type(_)
    )
}

/// Whether the publication rebase sees every effect of an ALTER TABLE in the
/// catalog maps it compares. An identity restart moves only a sequence
/// cursor, which the comparison ignores, and a type change's USING
/// expression is not classified.
fn alter_table_effects_are_tracked(operation: &crate::sql::AlterTableOperation) -> bool {
    use crate::sql::AlterTableOperation;
    match operation {
        AlterTableOperation::Multiple { operations } => {
            operations.iter().all(alter_table_effects_are_tracked)
        }
        AlterTableOperation::AlterColumnIdentity { .. }
        | AlterTableOperation::AlterColumnType { .. } => false,
        _ => true,
    }
}

/// Whether a statement's change is stored once it has run: a write outside a
/// transaction publishes by itself. A deadline or a cancel that comes later
/// may not report the statement as failed (#2117).
fn stored_by_now(session: &CassieSession, logical: &crate::planner::logical::LogicalPlan) -> bool {
    !session.is_transaction_active()
        && (logical.command.is_some()
            || logical
                .ctes
                .iter()
                .any(crate::sql::binder::cte_bodies::cte_is_modifying))
}

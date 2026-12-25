//! Keep conversion and response preparation inside the originating query lifecycle.

use cassie_runtime::cache::ExecutionMode;
#[cfg(test)]
pub(crate) mod authority_test_hooks;

use std::time::Instant;

use crate::sql::ast::{AlterSchemaOperation, AlterTableOperation, ParsedStatement, QueryStatement};
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

use super::{Cassie, CassieSession, QueryExplainOutput};
use crate::runtime::{PgwireQueryAdmission, RunningQueryGuard};
use cassie_runtime::CassieError;

impl Cassie {
    /// Embedded standalone dependent renames and column type changes use the
    /// existing transactional DDL overlay, matching the PostgreSQL wire's
    /// implicit transaction owner.
    pub(super) fn execute_parsed_statement_with_ddl_transaction(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        fingerprint: u64,
        params: Vec<Value>,
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        let owns_transaction =
            !session.is_transaction_active() && Self::requires_ddl_transaction(&parsed.statement);
        if owns_transaction {
            session.begin_implicit_transaction_for_operation(authority)?;
        }
        let result = self.execute_parsed_statement_core_for_operation(
            session,
            parsed,
            fingerprint,
            params,
            mode,
            (controls, authority),
        );
        if !owns_transaction {
            return result;
        }
        match result {
            Ok(result) => {
                self.commit_transaction_with_controls(session, controls)?;
                Ok(result)
            }
            Err(error) => {
                session.rollback_for_operation(authority)?;
                Err(error)
            }
        }
    }

    /// Whether a failure halfway through `statement` would leave other
    /// definitions behind, or, once a type change deleted the old rows, no rows.
    fn requires_ddl_transaction(statement: &QueryStatement) -> bool {
        let is_staged = |operation: &AlterTableOperation| {
            matches!(
                operation,
                AlterTableOperation::RenameTo { .. }
                    | AlterTableOperation::RenameColumn { .. }
                    | AlterTableOperation::AlterColumnType { .. }
            )
        };
        match statement {
            QueryStatement::AlterSequence(alter) => {
                alter.rename_to.is_some() || alter.owned_by.is_some()
            }
            QueryStatement::AlterTable(alter) => match &alter.operation {
                AlterTableOperation::Multiple { operations } => operations.iter().any(is_staged),
                operation => is_staged(operation),
            },
            QueryStatement::AlterSchema(alter) => {
                matches!(&alter.operation, AlterSchemaOperation::RenameTo { .. })
            }
            _ => false,
        }
    }

    pub(super) fn execute_sql_with_mode_and_cancellation(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        mode: ExecutionMode,
        cancellation: QueryCancellationHandle,
    ) -> Result<QueryResult, CassieError> {
        self.execute_sql_converted(
            session,
            sql,
            params,
            (mode, (cancellation, None)),
            |result, _| Ok(result),
        )
    }

    /// # Errors
    /// Returns query admission, execution, interruption, or result conversion errors.
    pub fn execute_sql_with_cancellation_converted<T>(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        cancellation: &QueryCancellationHandle,
        convert: impl FnOnce(QueryResult, &QueryExecutionControls) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        self.execute_sql_converted(
            session,
            sql,
            params,
            (ExecutionMode::SimpleQuery, (cancellation.clone(), None)),
            convert,
        )
    }

    /// Runs the query of a wire `COPY ... TO`, on the worker it waited for.
    ///
    /// # Errors
    /// Returns query admission, execution or interruption errors.
    #[doc(hidden)]
    pub fn execute_admitted_copy_query(
        &self,
        session: &CassieSession,
        sql: &str,
        (cancellation, admission): (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    ) -> Result<QueryResult, CassieError> {
        self.execute_sql_converted(
            session,
            sql,
            Vec::new(),
            (
                ExecutionMode::SimpleQuery,
                (cancellation.clone(), admission),
            ),
            |result, _| Ok(result),
        )
    }

    #[doc(hidden)]
    pub fn execute_copy_where_with_controls(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_copy_where_inner(session, sql, params, controls, None)
    }

    #[doc(hidden)]
    pub fn execute_copy_where_with_authority(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        controls: &QueryExecutionControls,
        authority: &super::FailureAuthority,
    ) -> Result<QueryResult, CassieError> {
        self.execute_copy_where_inner(session, sql, params, controls, Some(authority))
    }

    fn execute_copy_where_inner(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        controls: &QueryExecutionControls,
        authority: Option<&super::FailureAuthority>,
    ) -> Result<QueryResult, CassieError> {
        let operation_session = session.with_operation_failure_authority(authority);
        let session = &operation_session;
        let started = Instant::now();
        session.note_operation_worker_started();
        let _scope = crate::midge::adapter::PublicationControlScope::enter(Some(controls));
        if let Some((result, authority)) =
            self.quarantined_sql_result_with_authority(session, sql, controls)
        {
            let rows = result.as_ref().map_or(0, QueryResult::row_count);
            self.finish_converted_query(
                session,
                started,
                controls,
                &result,
                rows,
                Some(&authority),
            );
            return result;
        }
        // A wire COPY holds one worker while it evaluates all of its rows.
        let running = if self.runtime.thread_holds_query_worker() {
            None
        } else {
            let Some(running) = self.runtime.try_begin_running_statement() else {
                session.reject_operation_admission();
                return Err(CassieError::Execution(
                    "query admission exhausted".to_owned(),
                ));
            };
            Some(running)
        };
        let local_authority = authority
            .is_none()
            .then(|| super::FailureAuthority::capture_for_operation(session));
        let authority = authority
            .or(local_authority.as_ref())
            .expect("COPY failure authority");
        self.runtime.record_query_memory(controls);
        let result = self.execute_sql_core_for_operation(
            session,
            sql,
            params,
            ExecutionMode::SimpleQuery,
            (controls, Some(authority)),
        );
        let rows = result.as_ref().map_or(0, QueryResult::row_count);
        self.finish_converted_query(session, started, controls, &result, rows, Some(authority));
        drop(running);
        if self.check_storage_recovery_required().is_ok() {
            let _ = self.run_deferred_schema_cleanup();
        }
        result
    }

    fn execute_sql_converted<T>(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        execution: (
            ExecutionMode,
            (QueryCancellationHandle, Option<PgwireQueryAdmission>),
        ),
        convert: impl FnOnce(QueryResult, &QueryExecutionControls) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let (mode, (cancellation, admission)) = execution;
        let started = admission
            .as_ref()
            .map_or_else(Instant::now, |admission| admission.started);
        session.note_operation_worker_started();
        let (waited_for, mut controls) =
            self.converted_statement_controls(session, (cancellation, admission), started)?;
        let waited_for = waited_for.map(RunningQueryGuard::on_this_thread);
        let quarantine = self.quarantined_sql_result_with_authority(session, sql, &controls);
        #[cfg(test)]
        if quarantine.is_none() {
            authority_test_hooks::after_healthy_recovery_check(self, session);
        }
        if let Some((result, authority)) = quarantine {
            let mut rows = 0;
            let result = result.and_then(|result| {
                rows = result.row_count();
                controls.retire_rest_deadline_for_conversion();
                convert(result, &controls)
            });
            self.finish_converted_query(
                session,
                started,
                &controls,
                &result,
                rows,
                Some(&authority),
            );
            return result;
        }
        let Some(running) = waited_for.or_else(|| self.runtime.try_begin_running_statement())
        else {
            session.reject_operation_admission();
            return Err(CassieError::Execution(
                "query admission exhausted".to_owned(),
            ));
        };
        #[cfg(test)]
        authority_test_hooks::after_admission_before_capture(self, session);
        #[cfg(test)]
        let authority =
            super::FailureAuthority::capture_for_operation_with_contention(session, || {
                authority_test_hooks::on_capture_contended(self, session, &mut controls);
            });
        #[cfg(not(test))]
        let authority = super::FailureAuthority::capture_for_operation(session);
        #[cfg(test)]
        authority_test_hooks::after_root_capture(self, session, &authority);
        self.runtime.record_query_memory(&controls);
        let mut rows = 0;
        let result = CassieSession::ensure_admitted_operation_owner(&authority)
            .and_then(|()| {
                self.execute_sql_core_for_operation(
                    session,
                    sql,
                    params,
                    mode,
                    (&controls, Some(&authority)),
                )
            })
            .map_err(|error| controls.with_deadline_provenance(error))
            .and_then(|result| {
                rows = result.row_count();
                // This result already reached the SQL outcome boundary. Keep
                // the existing independent conversion controls for its response.
                controls.retire_rest_deadline_for_conversion();
                convert(result, &controls)
            });
        self.finish_converted_query(session, started, &controls, &result, rows, Some(&authority));
        drop(running);
        if self.check_storage_recovery_required().is_ok() {
            let _ = self.run_deferred_schema_cleanup();
        }
        result
    }

    /// The controls of a converted statement. A wire `COPY` has waited for its
    /// worker before it reached this thread, and brings both along.
    fn converted_statement_controls(
        &self,
        session: &CassieSession,
        (cancellation, admission): (QueryCancellationHandle, Option<PgwireQueryAdmission>),
        started: Instant,
    ) -> Result<(Option<RunningQueryGuard>, QueryExecutionControls), CassieError> {
        if admission.is_some() {
            return self.claim_pgwire_statement(session, (&cancellation, admission));
        }
        let mut controls = self
            .runtime
            .query_controls_with_cancellation(started, cancellation);
        session.apply_statement_timeout(&mut controls, started);
        Ok((None, controls))
    }

    /// # Errors
    /// Returns admission, planning, interruption, or explain-output conversion errors.
    pub fn explain_sql_with_cancellation_converted<T>(
        &self,
        session: &CassieSession,
        sql: &str,
        params: Vec<Value>,
        cancellation: &QueryCancellationHandle,
        convert: impl FnOnce(QueryExplainOutput, &QueryExecutionControls) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        self.check_storage_recovery_required()?;
        let started = Instant::now();
        let Some(running) = self.runtime.try_begin_running_statement() else {
            session.reject_operation_admission();
            return Err(CassieError::Execution(
                "query admission exhausted".to_owned(),
            ));
        };
        let mut controls = self
            .runtime
            .query_controls_with_cancellation(started, cancellation.clone());
        session.apply_statement_timeout(&mut controls, started);
        #[cfg(test)]
        let authority =
            super::FailureAuthority::capture_for_operation_with_contention(session, || {
                authority_test_hooks::on_capture_contended(self, session, &mut controls);
            });
        #[cfg(not(test))]
        let authority = super::FailureAuthority::capture_for_operation(session);
        self.runtime.record_query_memory(&controls);
        let mut rows = 0;
        let result = CassieSession::ensure_admitted_operation_owner(&authority)
            .and_then(|()| {
                self.explain_sql_core_for_operation(
                    session,
                    sql,
                    params,
                    (&controls, Some(&authority)),
                )
            })
            .map_err(|error| controls.with_deadline_provenance(error))
            .and_then(|output| {
                rows = output.result().row_count();
                controls.retire_rest_deadline_for_conversion();
                convert(output, &controls)
            });
        self.finish_converted_query(session, started, &controls, &result, rows, Some(&authority));
        drop(running);
        if self.check_storage_recovery_required().is_ok() {
            let _ = self.run_deferred_schema_cleanup();
        }
        result
    }

    fn finish_converted_query<T>(
        &self,
        session: &CassieSession,
        started: Instant,
        controls: &QueryExecutionControls,
        result: &Result<T, CassieError>,
        rows: usize,
        authority: Option<&super::FailureAuthority>,
    ) {
        self.runtime.record_query_memory(controls);
        match result {
            Ok(_) => self.runtime.record_query_success(started.elapsed(), rows),
            Err(error) => {
                self.runtime.record_query_error(started.elapsed(), error);
                if let Some(authority) = authority {
                    authority.mark_failed_if_current(session);
                }
            }
        }
    }
}

use cassie_runtime::cache::ExecutionMode;
#[cfg(test)]
#[path = "query_prepared/authority_capture_tests.rs"]
mod authority_capture_tests;
#[cfg(test)]
#[path = "query_prepared/authority_test_hooks.rs"]
pub(super) mod authority_test_hooks;
#[cfg(test)]
#[path = "query_prepared/authority_tests.rs"]
mod authority_tests;
#[cfg(test)]
#[path = "query_prepared/burst_admission_tests.rs"]
mod burst_admission_tests;
#[cfg(test)]
#[path = "query_prepared/refused_admission_tests.rs"]
mod refused_admission_tests;

use std::sync::Arc;
use std::time::Instant;

use crate::runtime::{PgwireQueryAdmission, PgwireWorkerAdmission};
use crate::sql::ast::QueryStatement;

use super::{Cassie, CassieSession, Value};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

#[doc(hidden)]
pub struct PgwireSqlPrepared {
    pub query: Arc<str>,
    pub parsed: crate::sql::ast::ParsedStatement,
    pub parameter_types: Vec<i32>,
}

impl Cassie {
    #[doc(hidden)]
    /// Returns the protocol view of a SQL `PREPARE` statement.
    ///
    /// # Errors
    /// Returns an error when the stored SQL or one of its declared types cannot
    /// be resolved in the current session.
    pub fn pgwire_sql_prepared(
        &self,
        session: &CassieSession,
        name: &str,
    ) -> Result<Option<PgwireSqlPrepared>, CassieError> {
        let Some((query, parameter_types)) = session.with_session_objects(|objects| {
            objects.prepared(name).map(|prepared| {
                (
                    Arc::clone(&prepared.body_sql),
                    prepared.parameter_types.clone(),
                )
            })
        }) else {
            return Ok(None);
        };
        let parsed = self.parse_statement_for_session(Some(session), &query)?;
        let database = session.current_database().unwrap_or(&self.default_database);
        let parameter_types = parameter_types
            .iter()
            .map(|name| {
                if name.is_empty() {
                    return Ok(0);
                }
                let data_type = self
                    .parse_data_type_for_session(Some(session), name)
                    .map_err(CassieError::Parse)?;
                let oid = if matches!(&data_type, crate::types::DataType::Vector(_)) {
                    crate::catalog::object_identity::type_oid_for_database(
                        &self.catalog,
                        database,
                        &data_type,
                    )
                    .ok_or_else(|| {
                        CassieError::Planner(format!("type \"{name}\" does not exist"))
                    })?
                } else {
                    data_type.type_oid()
                };
                i32::try_from(oid).map_err(|_| {
                    CassieError::Parse(format!("type \"{name}\" has no wire identity"))
                })
            })
            .collect::<Result<Vec<_>, CassieError>>()?;
        Ok(Some(PgwireSqlPrepared {
            query,
            parsed,
            parameter_types,
        }))
    }

    /// Starts a wire statement's controls before asynchronous admission.
    /// Ordinary statements wait for a SQL worker until their own deadline,
    /// cancellation or shutdown; transaction controls bypass that cap so
    /// blocked sessions can still release their resources.
    #[doc(hidden)]
    pub async fn prepare_pgwire_query_admission(
        &self,
        session: &CassieSession,
        statement: &QueryStatement,
        cancellation: &QueryCancellationHandle,
    ) -> Option<PgwireQueryAdmission> {
        let completes_transaction = completes_transaction(statement);
        if !completes_transaction && self.check_storage_recovery_required().is_err() {
            return None;
        }
        let started = Instant::now();
        let controls = self.pgwire_query_controls(session, cancellation, started);
        #[cfg(feature = "transport-test-hooks")]
        let mut observed = self
            .runtime
            .pgwire_admission_probe
            .begin(|| session.backend_pid());
        let worker = if completes_transaction {
            PgwireWorkerAdmission::CompleteTransaction
        } else if let Some(permit) = super::activity_read::reads_only_activity(statement)
            .then(|| self.runtime.try_reserve_activity_reader())
            .flatten()
        {
            PgwireWorkerAdmission::Reserved(permit)
        } else {
            let _wait = session.begin_wait(cassie_runtime::backend_wait::WaitKind::QueryWorker);
            match self
                .runtime
                .reserve_pgwire_query_worker_observed(
                    &controls,
                    cancellation,
                    #[cfg(feature = "transport-test-hooks")]
                    observed.as_deref_mut(),
                )
                .await
            {
                Ok(Some(permit)) => PgwireWorkerAdmission::Reserved(permit),
                Ok(None) => {
                    self.runtime.record_query_admission_rejection();
                    PgwireWorkerAdmission::Refused(query_admission_exhausted())
                }
                Err(error) => PgwireWorkerAdmission::Refused(error),
            }
        };
        Some(PgwireQueryAdmission {
            runtime: Arc::downgrade(&self.runtime),
            cancellation: cancellation.clone(),
            started,
            controls,
            worker,
            #[cfg(feature = "transport-test-hooks")]
            observed,
        })
    }

    fn pgwire_query_controls(
        &self,
        session: &CassieSession,
        cancellation: &QueryCancellationHandle,
        started: Instant,
    ) -> QueryExecutionControls {
        let mut controls = self
            .runtime
            .query_controls_with_cancellation(started, cancellation.clone());
        session.apply_statement_timeout(&mut controls, started);
        controls
    }

    /// # Errors
    /// Returns an error when the prepared statement cannot be admitted, bound, or executed.
    pub fn execute_parsed_sql_with_cancellation(
        &self,
        session: &CassieSession,
        statement: (crate::sql::ast::ParsedStatement, &str),
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: ExecutionMode,
        cancellation: &QueryCancellationHandle,
    ) -> Result<QueryResult, CassieError> {
        self.execute_parsed_sql_retaining_controls(
            session,
            statement,
            sql_fingerprint,
            parameters,
            mode,
            cancellation,
        )
        .map(|(result, _)| result)
    }

    #[doc(hidden)]
    /// # Errors
    /// Returns an error when the prepared statement cannot be admitted, bound, or executed.
    pub fn execute_parsed_sql_retaining_controls(
        &self,
        session: &CassieSession,
        statement: (crate::sql::ast::ParsedStatement, &str),
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: ExecutionMode,
        cancellation: &QueryCancellationHandle,
    ) -> Result<(QueryResult, QueryExecutionControls), CassieError> {
        self.execute_admitted_parsed_sql_retaining_controls(
            session,
            statement,
            sql_fingerprint,
            parameters,
            mode,
            (cancellation, None),
        )
    }

    #[doc(hidden)]
    /// # Errors
    /// Returns an error when the prepared statement cannot be admitted, bound, or executed.
    pub fn execute_admitted_parsed_sql_retaining_controls(
        &self,
        session: &CassieSession,
        statement: (crate::sql::ast::ParsedStatement, &str),
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: ExecutionMode,
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    ) -> Result<(QueryResult, QueryExecutionControls), CassieError> {
        let (result, controls) = self.execute_admitted_portal_retaining_controls(
            session,
            statement,
            sql_fingerprint,
            parameters,
            (mode, None),
            admission,
        )?;
        Ok((result.fitted()?, controls))
    }

    /// Executes an admitted prepared portal with an optional scoped native sort offer.
    ///
    /// # Errors
    /// Returns the normal prepared execution or native sort admission error.
    #[doc(hidden)]
    pub fn execute_admitted_portal_retaining_controls(
        &self,
        session: &CassieSession,
        statement: (crate::sql::ast::ParsedStatement, &str),
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: (
            ExecutionMode,
            Option<super::transport::portal::sorted::SortSpillOffer>,
        ),
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    ) -> Result<
        (
            super::transport::portal::sorted::PreparedPortalOutput,
            QueryExecutionControls,
        ),
        CassieError,
    > {
        self.execute_admitted_wire_output(
            session,
            statement,
            sql_fingerprint,
            parameters,
            (mode.0, mode.1.map(super::query_bound::WireOutput::Sort)),
            admission,
        )
    }

    /// Streams a direct table projection under the ordinary statement snapshot.
    /// Unsupported sources use the regular SELECT result before any rows are sent.
    ///
    /// # Errors
    /// Returns admission, SQL execution, output or interruption errors.
    #[doc(hidden)]
    pub fn execute_admitted_copy_stream(
        &self,
        session: &CassieSession,
        sql: &str,
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
        mut sink: impl FnMut(&QueryExecutionControls, QueryResult) -> Result<(), CassieError>,
    ) -> Result<usize, CassieError> {
        use super::transport::portal::sorted::PreparedPortalOutput;
        let (parsed, fingerprint) =
            self.parse_statement_with_fingerprint_for_session(Some(session), sql)?;
        let (output, controls) = self.execute_admitted_wire_output(
            session,
            (parsed, sql),
            fingerprint,
            (Vec::new(), &[]),
            (
                ExecutionMode::SimpleQuery,
                Some(super::query_bound::WireOutput::Copy(&mut sink)),
            ),
            admission,
        )?;
        match output {
            PreparedPortalOutput::Streamed(rows) => Ok(rows),
            other => {
                let result = other.fitted()?;
                let rows = result.row_count();
                sink(&controls, result)?;
                Ok(rows)
            }
        }
    }

    fn execute_admitted_wire_output(
        &self,
        session: &CassieSession,
        statement: (crate::sql::ast::ParsedStatement, &str),
        sql_fingerprint: u64,
        parameters: (Vec<Value>, &[i32]),
        mode: (ExecutionMode, Option<super::query_bound::WireOutput<'_>>),
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    ) -> Result<
        (
            super::transport::portal::sorted::PreparedPortalOutput,
            QueryExecutionControls,
        ),
        CassieError,
    > {
        use super::transport::portal::sorted::PreparedPortalOutput;

        let (mode, offer) = mode;
        let (cancellation, admission) = admission;
        let admission = self.matching_pgwire_admission(cancellation, admission, || {
            completes_transaction(&statement.0.statement)
        });
        self.execute_pgwire_operation_retaining_controls(
            session,
            (cancellation, admission),
            PreparedPortalOutput::row_count,
            |controls, authority| {
                let operation_session = session.with_operation_failure_authority(authority);
                let session = &operation_session;
                let (parsed, sql) = statement;
                if let Some(result) =
                    self.quarantined_statement_result(session, &parsed.statement, controls)
                {
                    return result.map(PreparedPortalOutput::Fitted);
                }
                let execution_session =
                    session.with_statement(sql, controls, Some(&self.statement_resources))?;
                self.execute_pgwire_statement_with_spill_offer(
                    &execution_session,
                    parsed,
                    sql_fingerprint,
                    parameters,
                    mode,
                    (controls, authority, offer),
                )
            },
        )
    }

    /// # Errors
    /// Returns authorization, parsing, execution, or interruption errors.
    pub fn execute_pgwire_sql_with_cancellation(
        &self,
        session: &CassieSession,
        query: (&str, &str),
        cancellation: &QueryCancellationHandle,
    ) -> Result<QueryResult, CassieError> {
        self.execute_pgwire_sql_retaining_controls(session, query, cancellation)
            .map(|(result, _)| result)
    }

    #[doc(hidden)]
    /// # Errors
    /// Returns authorization, parsing, execution, or interruption errors.
    pub fn execute_pgwire_sql_retaining_controls(
        &self,
        session: &CassieSession,
        query: (&str, &str),
        cancellation: &QueryCancellationHandle,
    ) -> Result<(QueryResult, QueryExecutionControls), CassieError> {
        self.execute_admitted_pgwire_sql_retaining_controls(session, query, (cancellation, None))
    }

    #[doc(hidden)]
    /// # Errors
    /// Returns authorization, parsing, execution, or interruption errors.
    pub fn execute_admitted_pgwire_sql_retaining_controls(
        &self,
        session: &CassieSession,
        query: (&str, &str),
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    ) -> Result<(QueryResult, QueryExecutionControls), CassieError> {
        let (output, controls) =
            self.execute_admitted_pgwire_sql_with_spill(session, query, admission, None)?;
        Ok((output.fitted()?, controls))
    }

    /// A simple query can offer ordered scratch under its original statement admission.
    ///
    /// # Errors
    /// Returns the original SQL errors or native scratch admission and staging errors.
    #[doc(hidden)]
    pub fn execute_admitted_pgwire_sql_with_spill(
        &self,
        session: &CassieSession,
        query: (&str, &str),
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
        offer: Option<super::transport::portal::sorted::SortSpillOffer>,
    ) -> Result<
        (
            super::transport::portal::sorted::PreparedPortalOutput,
            QueryExecutionControls,
        ),
        CassieError,
    > {
        use super::transport::portal::sorted::PreparedPortalOutput;
        let (cancellation, admission) = admission;
        let admission = self.matching_pgwire_admission(cancellation, admission, || {
            crate::sql::parser::parse_statement(query.0)
                .is_ok_and(|parsed| completes_transaction(&parsed.statement))
        });
        self.execute_pgwire_operation_retaining_controls(
            session,
            (cancellation, admission),
            PreparedPortalOutput::row_count,
            |controls, authority| {
                let operation_session = session.with_operation_failure_authority(authority);
                let session = &operation_session;
                let (sql, frontend_sql) = query;
                if let Some(result) = self.quarantined_sql_result(session, sql, controls) {
                    return result.map(PreparedPortalOutput::Fitted);
                }
                let execution_session = session.with_statement(
                    frontend_sql,
                    controls,
                    Some(&self.statement_resources),
                )?;
                #[cfg(test)]
                authority_test_hooks::after_statement_text(self, session);
                let session = &execution_session;
                if session.user.is_empty() {
                    return Err(CassieError::Unauthorized);
                }
                self.ensure_session_database_access(session)?;
                if let Some(error) = cassie_runtime::error::unsupported_sql_error(sql) {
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
                self.runtime.record_sql_parse();
                let start = controls
                    .statement_work()
                    .observes_phases()
                    .then(std::time::Instant::now);
                let (parsed, sql_fingerprint) =
                    self.parse_statement_with_fingerprint_for_session(Some(session), sql)?;
                if let Some(start) = start {
                    controls.statement_work().record_parse(start.elapsed());
                }
                self.execute_pgwire_statement_with_spill_offer(
                    session,
                    parsed,
                    sql_fingerprint,
                    (Vec::new(), &[]),
                    ExecutionMode::SimpleQuery,
                    (
                        controls,
                        authority,
                        offer.map(super::query_bound::WireOutput::Sort),
                    ),
                )
            },
        )
    }

    #[cfg(test)]
    fn execute_pgwire_query(
        &self,
        session: &CassieSession,
        cancellation: &QueryCancellationHandle,
        execute: impl FnOnce(
            &QueryExecutionControls,
            Option<&super::FailureAuthority>,
        ) -> Result<QueryResult, CassieError>,
    ) -> Result<QueryResult, CassieError> {
        self.execute_pgwire_operation(session, cancellation, QueryResult::row_count, execute)
    }

    pub(super) fn execute_pgwire_operation<T>(
        &self,
        session: &CassieSession,
        cancellation: &QueryCancellationHandle,
        row_count: impl FnOnce(&T) -> usize,
        execute: impl FnOnce(
            &QueryExecutionControls,
            Option<&super::FailureAuthority>,
        ) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        self.execute_pgwire_operation_retaining_controls(
            session,
            (cancellation, None),
            row_count,
            execute,
        )
        .map(|(result, _)| result)
    }

    fn execute_pgwire_operation_retaining_controls<T>(
        &self,
        session: &CassieSession,
        admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
        row_count: impl FnOnce(&T) -> usize,
        execute: impl FnOnce(
            &QueryExecutionControls,
            Option<&super::FailureAuthority>,
        ) -> Result<T, CassieError>,
    ) -> Result<(T, QueryExecutionControls), CassieError> {
        let (cancellation, admission) = admission;
        #[cfg(feature = "transport-test-hooks")]
        let mut admission = admission;
        #[cfg(feature = "transport-test-hooks")]
        let _observed_worker = admission
            .as_mut()
            .and_then(|admission| admission.observed.take())
            .map(crate::runtime::pgwire_admission_probe::ObservedRequest::enter_worker);
        let query_started = admission
            .as_ref()
            .map_or_else(Instant::now, |admission| admission.started);
        session.note_operation_worker_started();
        let recovery_required = self.check_storage_recovery_required().is_err();
        #[cfg(test)]
        if !recovery_required {
            authority_test_hooks::after_healthy_check(self, session);
        }
        let (worker, controls) = admission.map_or((None, None), |admission| {
            (Some(admission.worker), Some(admission.controls))
        });
        let running_guard = self
            .pgwire_running_query(session, worker, recovery_required)?
            .map(crate::runtime::RunningQueryGuard::on_this_thread);
        let controls = controls
            .unwrap_or_else(|| self.pgwire_query_controls(session, cancellation, query_started));
        #[cfg(test)]
        let mut controls = controls;
        #[cfg(test)]
        if running_guard.is_some() {
            authority_test_hooks::after_admission(self, session);
        }
        #[cfg(test)]
        let authority = Some({
            super::FailureAuthority::capture_for_operation_with_contention(session, || {
                authority_test_hooks::on_capture_contended(self, session, &mut controls);
            })
        });
        #[cfg(not(test))]
        let authority = Some(super::FailureAuthority::capture_for_operation(session));
        #[cfg(test)]
        if let Some(authority) = authority.as_ref() {
            super::query_lifecycle::authority_test_hooks::after_root_capture(
                self, session, authority,
            );
        }
        self.runtime.record_query_memory(&controls);
        let result = authority
            .as_ref()
            .map_or(Ok(()), |authority| {
                CassieSession::ensure_admitted_operation_owner(authority)
            })
            .and_then(|()| execute(&controls, authority.as_ref()));
        #[cfg(test)]
        authority_test_hooks::after_worker_result(
            self,
            session,
            authority.as_ref(),
            result.is_ok(),
        );
        let elapsed = query_started.elapsed();
        self.runtime.record_query_memory(&controls);

        match &result {
            Ok(result) => self
                .runtime
                .record_query_success(elapsed, row_count(result)),
            Err(error) => {
                self.runtime.record_query_error(elapsed, error);
                if let Some(authority) = authority.as_ref() {
                    authority.mark_failed_if_current(session);
                }
            }
        }

        drop(running_guard);
        if self.check_storage_recovery_required().is_ok() {
            let _ = self.run_deferred_schema_cleanup();
        }
        result.map(|result| (result, controls))
    }

    /// The worker and controls of a wire statement that runs outside
    /// `execute_pgwire_operation`, such as one page of a table cursor. The
    /// controls carry the session's `statement_timeout`.
    pub(super) fn claim_pgwire_statement(
        &self,
        session: &CassieSession,
        (cancellation, admission): (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    ) -> Result<
        (
            Option<crate::runtime::RunningQueryGuard>,
            QueryExecutionControls,
        ),
        CassieError,
    > {
        let admission = self.matching_pgwire_admission(cancellation, admission, || false);
        let started = admission
            .as_ref()
            .map_or_else(Instant::now, |admission| admission.started);
        session.note_operation_worker_started();
        let recovery_required = self.check_storage_recovery_required().is_err();
        let (worker, controls) = admission.map_or((None, None), |admission| {
            (Some(admission.worker), Some(admission.controls))
        });
        let running = self.pgwire_running_query(session, worker, recovery_required)?;
        let controls =
            controls.unwrap_or_else(|| self.pgwire_query_controls(session, cancellation, started));
        Ok((running, controls))
    }

    fn matching_pgwire_admission(
        &self,
        cancellation: &QueryCancellationHandle,
        admission: Option<PgwireQueryAdmission>,
        is_completion: impl FnOnce() -> bool,
    ) -> Option<PgwireQueryAdmission> {
        admission.filter(|admission| {
            std::ptr::eq(admission.runtime.as_ptr(), Arc::as_ptr(&self.runtime))
                && admission.cancellation.is_same_request(cancellation)
                && (!matches!(admission.worker, PgwireWorkerAdmission::CompleteTransaction)
                    || is_completion())
        })
    }

    fn pgwire_running_query(
        &self,
        session: &CassieSession,
        admission: Option<PgwireWorkerAdmission>,
        recovery_required: bool,
    ) -> Result<Option<crate::runtime::RunningQueryGuard>, CassieError> {
        if recovery_required {
            return Ok(None);
        }
        match admission {
            Some(PgwireWorkerAdmission::Reserved(permit)) => {
                return Ok(Some(self.runtime.begin_reserved_query(permit)));
            }
            Some(PgwireWorkerAdmission::CompleteTransaction) => return Ok(None),
            Some(PgwireWorkerAdmission::Refused(error)) => {
                if self.check_storage_recovery_required().is_err() {
                    return Ok(None);
                }
                session.reject_operation_admission();
                if session.user.is_empty() {
                    return Err(CassieError::Unauthorized);
                }
                // Schema attachment requires an admitted owner. Refusal performs only live checks.
                self.ensure_session_database_exists(session)?;
                self.ensure_session_connect_privilege(session)?;
                if session.is_transaction_failed() {
                    return Err(CassieError::failed_transaction());
                }
                return Err(error);
            }
            None => {}
        }
        if let Some(permit) = self.runtime.try_reserve_query_worker() {
            return Ok(Some(self.runtime.begin_reserved_query(permit)));
        }
        self.runtime.record_query_admission_rejection();
        if self.check_storage_recovery_required().is_err() {
            return Ok(None);
        }
        session.reject_operation_admission();
        Err(query_admission_exhausted())
    }
}

fn completes_transaction(statement: &QueryStatement) -> bool {
    matches!(statement, QueryStatement::Transaction(_))
}

fn query_admission_exhausted() -> CassieError {
    CassieError::Execution("query admission exhausted".to_string())
}

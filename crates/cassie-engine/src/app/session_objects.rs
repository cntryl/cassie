//! Execution of SQL-level prepared statements, cursors and `DISCARD`.

#[path = "session_objects/cursors.rs"]
mod cursors;
#[path = "session_objects/discard.rs"]
mod discard;
#[path = "session_objects/fetch_plan.rs"]
mod fetch_plan;
#[path = "session_objects/prepared.rs"]
mod prepared;
pub(crate) use prepared::parameter_type_display;

#[cfg(test)]
#[path = "session_objects/ownership_tests.rs"]
mod ownership_tests;

use super::{Cassie, CassieSession};
use crate::sql::ast::SessionObjectStatement;
use crate::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

/// How a session-object statement was submitted.
#[derive(Clone, Copy)]
pub(super) struct SessionObjectCall<'a> {
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) authority: Option<&'a super::FailureAuthority>,
    pub(super) mode: ExecutionMode,
    /// Whether results are described for the wire protocol.
    pub(super) wire_output: bool,
    /// The values of the statement's parameters and their type OIDs.
    pub(super) values: &'a [Value],
    pub(super) value_types: &'a [i32],
}

impl Cassie {
    pub(super) fn execute_session_object(
        &self,
        session: &CassieSession,
        statement: &SessionObjectStatement,
        raw_sql: &str,
        call: SessionObjectCall<'_>,
    ) -> Result<QueryResult, CassieError> {
        match statement {
            SessionObjectStatement::Discard(target) => {
                Self::execute_discard(session, *target, call.controls)
            }
            SessionObjectStatement::Prepare(prepare) => {
                self.execute_prepare(session, prepare, raw_sql, call)
            }
            SessionObjectStatement::Execute(execute) => {
                self.execute_prepared_sql(session, execute, call)
            }
            SessionObjectStatement::Deallocate(name) => {
                Self::execute_deallocate(session, name.as_deref(), call.controls)
            }
            SessionObjectStatement::DeclareCursor(declare) => {
                self.execute_declare(session, declare, raw_sql, call)
            }
            SessionObjectStatement::Fetch(fetch) => {
                Self::execute_fetch(session, fetch, call.controls)
            }
            SessionObjectStatement::CloseCursor(name) => {
                Self::execute_close(session, name.as_deref(), call.controls)
            }
            SessionObjectStatement::Unlisten
            | SessionObjectStatement::ResetSessionAuthorization
            | SessionObjectStatement::SetSessionAuthorization(None) => {
                command_result(statement.command_name(), call.controls)
            }
            SessionObjectStatement::SetSessionAuthorization(Some(role)) => {
                if role != &session.user {
                    return Err(CassieError::InvalidParameterValue(format!(
                        "cannot set session authorization to \"{role}\""
                    )));
                }
                command_result(statement.command_name(), call.controls)
            }
            SessionObjectStatement::SetConstraints(constraints) => {
                self.execute_set_constraints(session, constraints)?;
                command_result(statement.command_name(), call.controls)
            }
            SessionObjectStatement::LockTables(tables) => {
                self.execute_lock_tables(session, tables, call.controls)
            }
        }
    }

    /// `LOCK TABLE ... IN ACCESS SHARE MODE`. Nothing in Cassie conflicts with
    /// the mode except schema changes, which do not wait for readers.
    fn execute_lock_tables(
        &self,
        session: &CassieSession,
        tables: &[crate::sql::ast::IdentifierPath],
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        if !session.is_transaction_active() || session.is_implicit_transaction() {
            return Err(CassieError::Transaction {
                kind: cassie_runtime::error::TransactionErrorKind::NoActiveTransaction,
                message: "LOCK TABLE can only be used in transaction blocks".to_owned(),
            });
        }
        let context = self.binding_context_for_session(Some(session));
        for table in tables {
            crate::sql::binder::lockable_relation(table, &self.catalog, &context)?;
        }
        command_result("LOCK TABLE", controls)
    }

    /// The result columns a session-object statement returns.
    pub(super) fn describe_session_object(
        &self,
        session: Option<&CassieSession>,
        statement: &SessionObjectStatement,
        wire_output: bool,
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        let Some(session) = session else {
            return Ok(Vec::new());
        };
        match statement {
            SessionObjectStatement::Execute(execute) => {
                self.describe_prepared_sql(session, execute, wire_output)
            }
            SessionObjectStatement::Fetch(fetch) if !fetch.move_only => {
                Self::describe_fetch(session, fetch)
            }
            _ => Ok(Vec::new()),
        }
    }
}

/// A command-only result carrying `command` as its tag.
fn command_result(
    command: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, CassieError> {
    let mut result = QueryResult::try_builder(controls)?;
    result.try_set_command(command)?;
    result.finish()
}

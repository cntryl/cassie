//! Atomic table and index setup in an idle pgwire Simple Query.

use super::{query_implicit_ddl::lock_publication, Cassie, CassieSession, QueryStatement};
use crate::catalog::IndexKind;
use crate::sql::ParsedStatement;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;

#[must_use]
pub fn is_indexed_table_batch(statements: &[ParsedStatement]) -> bool {
    let [table, index] = statements else {
        return false;
    };
    matches!(
        (&table.statement, &index.statement),
        (QueryStatement::CreateTable(table), QueryStatement::CreateIndex(index))
            if table.as_query.is_none()
                && table.temporary.is_none()
                && index.kind == IndexKind::Scalar
                && table.table.as_str() == index.table.as_str()
    )
}

impl Cassie {
    /// Stage a table and its index using one publication owner.
    ///
    /// # Errors
    /// Returns an error if either statement or the single commit fails.
    #[doc(hidden)]
    pub fn execute_pgwire_indexed_table_batch(
        &self,
        session: &CassieSession,
        statements: &[String; 2],
        frontend_sql: &str,
        cancellation: &QueryCancellationHandle,
    ) -> Result<(), CassieError> {
        self.execute_pgwire_operation(
            session,
            cancellation,
            |()| 0,
            |controls, authority| {
                self.check_storage_recovery_required()?;
                if session.user.is_empty() {
                    return Err(CassieError::Unauthorized);
                }
                let operation = session.with_operation_failure_authority(authority);
                let session = operation.with_statement(
                    frontend_sql,
                    controls,
                    Some(&self.statement_resources),
                )?;
                if session.is_transaction_active() || session.is_transaction_failed() {
                    return Err(CassieError::Unsupported(
                        "indexed table setup requires an idle Simple Query".into(),
                    ));
                }

                let _intent = self.publication_intent.announce();
                let publication = lock_publication(self, controls, || {})?;
                let parsed = [
                    self.parse_statement_for_session(Some(&session), &statements[0])?,
                    self.parse_statement_for_session(Some(&session), &statements[1])?,
                ];
                if !is_indexed_table_batch(&parsed) {
                    return Err(CassieError::Unsupported(
                        "batch requires CREATE TABLE and its scalar CREATE INDEX".into(),
                    ));
                }

                session.begin_implicit_transaction_for_operation(authority)?;
                let execute = |parsed: ParsedStatement| {
                    self.runtime.record_sql_parse();
                    session.note_statement_projection_effect(&parsed.statement)?;
                    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
                    self.execute_bound_catalog_scoped_for_operation(
                        &session,
                        parsed,
                        fingerprint,
                        (Vec::new(), &[], true),
                        ExecutionMode::SimpleQuery,
                        (controls, authority, false),
                    )
                };
                let [table, index] = parsed;
                let results = match execute(table).and_then(|table| Ok([table, execute(index)?])) {
                    Ok(results) => results,
                    Err(error) => {
                        session.fail_operation_transaction();
                        return Err(error);
                    }
                };
                let [table_result, index_result] = results;
                if table_result.command() != "CREATE TABLE"
                    || index_result.command() != "CREATE INDEX"
                {
                    session.fail_operation_transaction();
                    return Err(CassieError::Execution(
                        "unexpected completion from indexed table setup".into(),
                    ));
                }
                self.commit_transaction_holding_catalog(&session, publication, controls)
            },
        )
    }
}

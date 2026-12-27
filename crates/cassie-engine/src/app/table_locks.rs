//! `LOCK TABLE`, and the waits of the statements that it keeps out.
//!
//! A statement that writes a table takes its lock as shared, and `LOCK TABLE`
//! takes it as exclusive. Both keep it to the end of the transaction. A query
//! takes none: it reads a snapshot, which a lock does not change.

use super::advisory_locks::{AdvisoryMode, StatementAdvisoryLocks};
use super::{Cassie, CassieSession, QueryStatement};
use crate::sql::ast::{IdentifierPath, LockTablesStatement, SessionObjectStatement, TableLockMode};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::{CassieError, QueryResult};

impl Cassie {
    /// A strong mode needs a privilege to change the table, as in `PostgreSQL`.
    pub(super) fn authorize_lock_tables(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        statement: &LockTablesStatement,
    ) -> Result<(), CassieError> {
        use crate::catalog::RoleObjectPrivilege as Privilege;
        let accepted: &[Privilege] = match statement.mode {
            TableLockMode::AccessShare => &[Privilege::Select],
            TableLockMode::Write => &[Privilege::Insert, Privilege::Update, Privilege::Delete],
            TableLockMode::Exclusive => &[Privilege::Update, Privilege::Delete],
        };
        for table in &statement.tables {
            let mut refusal = Ok(());
            for privilege in accepted {
                refusal = self.require_table_privilege(session, context, table, *privilege);
                if refusal.is_ok() {
                    break;
                }
            }
            refusal?;
        }
        Ok(())
    }

    pub(super) fn execute_lock_tables(
        &self,
        session: &CassieSession,
        statement: &LockTablesStatement,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        if !session.is_transaction_active() || session.is_statement_transaction() {
            return Err(CassieError::Transaction {
                kind: TransactionErrorKind::NoActiveTransaction,
                message: "LOCK TABLE can only be used in transaction blocks".to_owned(),
            });
        }
        let context = self.binding_context_for_session(Some(session));
        for table in &statement.tables {
            crate::sql::binder::lockable_relation(table, &self.catalog, &context)?;
            let mode = match statement.mode {
                TableLockMode::AccessShare => continue,
                TableLockMode::Write => AdvisoryMode::Shared,
                TableLockMode::Exclusive => AdvisoryMode::Exclusive,
            };
            let Some(id) = self.lockable_table(session, table) else {
                return Err(CassieError::Unsupported(format!(
                    "LOCK TABLE on \"{table}\" supports only IN ACCESS SHARE MODE: it is not a table"
                )));
            };
            session.take_table_lock(
                &self.statement_resources,
                (id, mode),
                !statement.nowait,
                controls,
            )?;
        }
        super::session_objects::command_result("LOCK TABLE", controls)
    }

    /// Waits until no other session keeps writers out of the tables that
    /// `statement` changes. The caller holds the value to the end of the statement.
    pub(super) fn lock_written_tables(
        &self,
        session: &CassieSession,
        statement: &QueryStatement,
        controls: &QueryExecutionControls,
    ) -> Result<Vec<StatementAdvisoryLocks>, CassieError> {
        let mut locks = Vec::new();
        let executed;
        let statement = match statement {
            QueryStatement::SessionObject(SessionObjectStatement::Execute(execute)) => {
                let Ok(prepared) = self.prepared_sql_query(session, execute) else {
                    return Ok(locks);
                };
                executed = prepared.statement;
                &executed
            }
            statement => statement,
        };
        for table in written_tables(statement) {
            // The statement itself reports a table that it cannot find.
            if let Some(id) = self.lockable_table(session, table) {
                locks.push(session.take_table_lock(
                    &self.statement_resources,
                    (id, AdvisoryMode::Shared),
                    true,
                    controls,
                )?);
            }
        }
        Ok(locks)
    }

    /// As [`Self::lock_written_tables`], for the resolved name of a `COPY` target.
    pub(super) fn lock_copied_table(
        &self,
        session: &CassieSession,
        table: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Option<StatementAdvisoryLocks>, CassieError> {
        let overlay = session.transaction_catalog_overlay();
        let catalog = overlay.as_ref().unwrap_or(&self.catalog);
        let Some(id) = catalog.collection_storage_id(table).filter(|id| *id != 0) else {
            return Ok(None);
        };
        let lock = (id, AdvisoryMode::Shared);
        session
            .take_table_lock(&self.statement_resources, lock, true, controls)
            .map(Some)
    }

    /// The storage id of a table with rows of its own.
    fn lockable_table(&self, session: &CassieSession, table: &IdentifierPath) -> Option<u64> {
        let overlay = session.transaction_catalog_overlay();
        let catalog = overlay.as_ref().unwrap_or(&self.catalog);
        let context = self.binding_context_using_catalog(Some(session), catalog);
        let name = crate::sql::binder::resolve_relation_path(table, catalog, &context).ok()?;
        catalog.collection_storage_id(&name).filter(|id| *id != 0)
    }
}

/// The tables that `statement` names as its targets, also in a `WITH` query.
fn written_tables(statement: &QueryStatement) -> Vec<&IdentifierPath> {
    let (table, ctes) = match statement {
        QueryStatement::Select(select) => (None, select.ctes.as_slice()),
        QueryStatement::Insert(insert) => (Some(&insert.table), insert.ctes.as_slice()),
        QueryStatement::Update(update) => (Some(&update.table), update.ctes.as_slice()),
        QueryStatement::Delete(delete) => (Some(&delete.table), delete.ctes.as_slice()),
        QueryStatement::Merge(merge) => (Some(&merge.table), merge.ctes.as_slice()),
        QueryStatement::AlterTable(alter) => (Some(&alter.table), &[][..]),
        QueryStatement::CreateIndex(index) => (Some(&index.table), &[][..]),
        QueryStatement::Truncate(truncate) => return truncate.tables.iter().collect(),
        _ => return Vec::new(),
    };
    let mut tables = Vec::from_iter(table);
    for cte in ctes {
        if let crate::sql::ast::CteQuery::Simple(statement) = &cte.query {
            tables.extend(written_tables(&statement.statement));
        }
    }
    tables
}

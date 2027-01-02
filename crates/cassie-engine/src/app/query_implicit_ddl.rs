//! Serialize schema setup from catalog staging through publication.

use cassie_runtime::cache::ExecutionMode;
use std::time::Duration;

use super::{Cassie, CassieSession, QueryStatement, Value};
use crate::catalog::IndexKind;
use crate::sql::{ast::AlterTableOperation, ParsedStatement};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

pub(super) fn serialized_wire_ddl(statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::CreateSchema(_)
        | QueryStatement::DropTable(_)
        | QueryStatement::DropSchema(_) => true,
        QueryStatement::CreateTable(table) => table.as_query.is_none(),
        QueryStatement::AlterTable(table) => match &table.operation {
            AlterTableOperation::Multiple { operations } => {
                !operations.is_empty() && operations.iter().all(is_idempotent_column_add)
            }
            operation => is_idempotent_column_add(operation),
        },
        QueryStatement::CreateIndex(index) => index.kind == IndexKind::Scalar,
        _ => false,
    }
}

fn is_idempotent_column_add(operation: &AlterTableOperation) -> bool {
    matches!(
        operation,
        AlterTableOperation::AddColumn {
            if_not_exists: true,
            ..
        }
    )
}

impl Cassie {
    pub(super) fn execute_serialized_implicit_ddl_for_operation(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        #[cfg(test)]
        super::query_prepared::authority_test_hooks::on_implicit_ddl(self, session, authority);
        // Both ordinary wire protocols already require a standalone DDL
        // statement. Keep its complete publication inside this worker, before
        // either protocol can expose CommandComplete or release this guard.
        let _intent = self.publication_intent.announce();
        let publication = lock_publication(self, controls, || {})?;
        let guarded_table = matches!(&parsed.statement, QueryStatement::CreateTable(table)
            if table.as_query.is_none() && table.like.is_none());
        let result = self.execute_bound_catalog_scoped_for_operation(
            session,
            parsed,
            fingerprint,
            parameters,
            mode,
            (controls, authority, guarded_table),
        )?;
        // The scoped execution has retired its thread-local staging scope.
        // Committing within that scope would stage the publication itself.
        self.commit_transaction_holding_catalog(session, publication, controls)?;
        Ok(result)
    }
}

pub(super) fn lock_publication<'a>(
    cassie: &'a Cassie,
    controls: &QueryExecutionControls,
    mut before_wait: impl FnMut(),
) -> Result<parking_lot::RecursiveRwLockWriteGuard<'a, ()>, CassieError> {
    loop {
        controls.check_interruption()?;
        before_wait();
        if let Some(publication) = cassie
            .statement_resources
            .try_exclude_statements(Duration::from_millis(2))
        {
            controls.check_interruption()?;
            return Ok(publication);
        }
    }
}

#[cfg(test)]
mod tests;

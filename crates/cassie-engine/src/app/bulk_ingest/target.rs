//! The table that a `COPY` writes and its columns.

use super::{copy_columns, Cassie, CassieError, CassieSession, CopyColumn, CopyStatement};
use crate::sql::ast::CopyFormat;

impl Cassie {
    /// The statement with the full name of its table.
    pub(super) fn copy_target(
        &self,
        session: &CassieSession,
        statement: &CopyStatement,
    ) -> Result<CopyStatement, CassieError> {
        let database = session.current_database().unwrap_or(&self.default_database);
        let context = self.binding_context_for_session(Some(session));
        let mut statement = statement.clone();
        if let Some(relation_database) = crate::catalog::relation_database_name(&statement.table) {
            if !relation_database.eq_ignore_ascii_case(database) {
                return Err(CassieError::Unsupported(
                    "cross-database relation references are not supported".to_string(),
                ));
            }
        } else {
            statement.table =
                crate::sql::binder::normalize_relation_name(&statement.table, &context)?;
        }
        validate_copy_request(self, session, &statement)?;
        Ok(statement)
    }

    /// The columns that the fields of a row fill, as the table is now.
    pub(super) fn copy_target_columns(
        &self,
        statement: &CopyStatement,
    ) -> Result<Vec<CopyColumn>, CassieError> {
        let schema = self
            .catalog
            .get_schema(&statement.table)
            .ok_or_else(|| CassieError::CollectionNotFound(statement.table.clone()))?;
        copy_columns(&self.catalog, statement, schema.fields.as_slice())
    }
}

fn validate_copy_request(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &CopyStatement,
) -> Result<(), CassieError> {
    if session.is_transaction_failed() {
        return Err(CassieError::failed_transaction());
    }
    if statement.format != CopyFormat::Csv {
        return Err(CassieError::Unsupported(
            "COPY only supports FORMAT csv".to_string(),
        ));
    }
    if cassie.catalog.is_materialized_projection(&statement.table)
        || cassie
            .catalog
            .materialized_projection_for_output(&statement.table)
            .is_some()
    {
        return Err(CassieError::Unsupported(format!(
            "materialized projection '{}' is read-only",
            statement.table
        )));
    }
    Ok(())
}

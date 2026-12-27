//! What a role without administrative rights may do with its own temporary tables.

use super::WithNames;
use crate::app::CassieSession;
use crate::catalog::RoleObjectPrivilege;
use crate::sql::ast::QueryStatement;
use cassie_binder::BindingContext;
use cassie_runtime::CassieError;

/// Whether a column default uses a sequence other than one that belongs to a
/// temporary table of the session.
pub(in crate::app::access) fn takes_foreign_sequence(
    constraint: &crate::catalog::FieldConstraint,
    context: &BindingContext,
) -> bool {
    constraint
        .default_sequence
        .as_ref()
        .is_some_and(|sequence| {
            let schema = crate::catalog::relation_schema_name(sequence);
            context.temporary_schema.as_ref() != Some(&schema)
        })
}

impl crate::app::Cassie {
    /// Accepts a statement that defines, changes or drops only temporary tables of
    /// the session and reads only what the role may read.
    pub(in crate::app::access) fn authorize_temporary(
        &self,
        session: &CassieSession,
        context: &BindingContext,
        statement: &QueryStatement,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        let owned = |table: &str| self.require_own_temporary(context, table);
        match statement {
            QueryStatement::CreateTable(table) if table.temporary.is_some() => {
                if let Some(like) = &table.like {
                    super::super::table_privilege(
                        &self.catalog,
                        &self.default_database,
                        session,
                        context,
                        &like.source,
                        RoleObjectPrivilege::Select,
                    )?;
                }
                table.as_query.as_ref().map_or(Ok(()), |query| {
                    let query = &query.query.statement;
                    self.authorize_non_admin_statement(session, context, query, names)
                })
            }
            QueryStatement::DropTable(drop) => {
                owned(&drop.table)?;
                drop.additional_tables
                    .iter()
                    .try_for_each(|table| owned(table))
            }
            QueryStatement::Truncate(truncate) => {
                truncate.tables.iter().try_for_each(|table| owned(table))
            }
            QueryStatement::AlterTable(alter)
                if !matches!(
                    alter.operation,
                    crate::sql::AlterTableOperation::ConfirmOwner { .. }
                ) =>
            {
                owned(&alter.table)
            }
            QueryStatement::CreateIndex(index) => owned(&index.table),
            _ => Err(CassieError::InsufficientPrivilege),
        }
    }

    fn require_own_temporary(
        &self,
        context: &BindingContext,
        table: &str,
    ) -> Result<(), CassieError> {
        let table = crate::sql::binder::resolve_relation_name(table, &self.catalog, context)?;
        let schema = crate::catalog::relation_schema_name(&table);
        if context.temporary_schema.as_ref() == Some(&schema) {
            Ok(())
        } else {
            Err(CassieError::InsufficientPrivilege)
        }
    }
}

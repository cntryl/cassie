//! Records the tables whose rows a schema change in a transaction reads (#2783).

use super::{Cassie, CassieSession, QueryError};
use crate::sql::ast::AlterTableOperation;
use cassie_storage::adapter::RowRead;

/// Called before the rows of `tables` are read, so that COMMIT can refuse the
/// change when another session has written to one of them since.
pub(crate) fn record<'a>(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    tables: impl IntoIterator<Item = &'a str>,
) -> Result<(), QueryError> {
    let Some(session) = session.filter(|session| session.is_transaction_active()) else {
        return Ok(());
    };
    let database = session
        .current_database()
        .unwrap_or(&cassie.default_database);
    let overlay = session.transaction_storage_overlay()?;
    for table in tables {
        let Some(storage_id) = cassie.catalog.collection_storage_id(table) else {
            continue;
        };
        let truncation_mark = cassie.midge.truncation_mark();
        // Nobody else writes to a table that this transaction created.
        let committed = {
            let _fresh = crate::app::StatementReadScope::enter(None);
            super::dml::committed_generation(cassie, database, Some(storage_id))?
        };
        if let Some((published, generation)) = committed {
            overlay.lock().record_row_read(
                &published,
                RowRead {
                    storage_id,
                    generation,
                    truncation_mark,
                },
            );
        }
    }
    Ok(())
}

/// Records what an `ALTER TABLE` of `table` reads.
pub(super) fn record_alteration(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    operation: &AlterTableOperation,
) -> Result<(), QueryError> {
    match operation {
        AlterTableOperation::Multiple { operations } => operations
            .iter()
            .try_for_each(|operation| record_alteration(cassie, session, table, operation)),
        AlterTableOperation::AddConstraint { constraints }
        | AlterTableOperation::AddColumn { constraints, .. } => {
            let parents = constraints
                .iter()
                .filter_map(|constraint| constraint.references_table.as_deref());
            record(cassie, session, std::iter::once(table).chain(parents))
        }
        AlterTableOperation::ValidateConstraint { name } => {
            let constraints = cassie.catalog.get_constraints(table);
            let parents = constraints
                .iter()
                .filter(|constraint| constraint.foreign_key_name.as_deref() == Some(name))
                .filter_map(|constraint| constraint.references_table.as_deref());
            record(cassie, session, std::iter::once(table).chain(parents))
        }
        AlterTableOperation::AddUniqueConstraintUsingIndex { .. }
        | AlterTableOperation::AlterColumnSetNotNull { .. }
        | AlterTableOperation::AlterColumnIdentity { .. }
        | AlterTableOperation::AlterColumnType { .. }
        | AlterTableOperation::DropColumn { .. }
        | AlterTableOperation::SetAccessMethod { .. } => record(cassie, session, [table]),
        AlterTableOperation::DropConstraint { .. }
        | AlterTableOperation::RenameConstraint { .. }
        | AlterTableOperation::RenameColumn { .. }
        | AlterTableOperation::RenameTo { .. }
        | AlterTableOperation::ConfirmOwner { .. }
        | AlterTableOperation::SetSchema { .. }
        | AlterTableOperation::IgnoredStorageParameters { .. }
        | AlterTableOperation::AlterColumnSetDefault { .. }
        | AlterTableOperation::AlterColumnDropDefault { .. }
        | AlterTableOperation::AlterColumnStorage { .. }
        | AlterTableOperation::AlterColumnDropNotNull { .. } => Ok(()),
    }
}

/// Records the new view `metadata` before its sources are read, so that COMMIT
/// can tell whether another session has emptied one of them since.
pub(super) fn record_built_view(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    metadata: &crate::catalog::ProjectionMeta,
) -> Result<(), QueryError> {
    let Some(session) = session.filter(|session| session.is_transaction_active()) else {
        return Ok(());
    };
    if let Some(version) = metadata.versions.first() {
        session
            .transaction_storage_overlay()?
            .lock()
            .record_built_view(version.created_ms, cassie.midge.truncation_mark());
    }
    Ok(())
}

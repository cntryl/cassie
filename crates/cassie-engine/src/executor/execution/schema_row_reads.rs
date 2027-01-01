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

/// Records the tables that rows of `child` reference when this transaction
/// created it. Other sessions do not know its foreign key, so only COMMIT can
/// find out that one of them changed a parent row.
pub(crate) fn record_parents_of_new_table<'a>(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    child: &str,
    parents: impl IntoIterator<Item = &'a str>,
) -> Result<(), QueryError> {
    if session.is_none_or(|session| session.transaction_catalog_overlay().is_none()) {
        return Ok(());
    }
    let published = cassie
        .catalog
        .collection_storage_id(child)
        .is_some_and(|id| {
            cassie
                .publication_catalog
                .contains_collection_storage_id(id)
        });
    if published {
        return Ok(());
    }
    let parents = parents
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    record(cassie, session, parents)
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
        | AlterTableOperation::DropColumn { .. }
        | AlterTableOperation::SetAccessMethod { .. } => record(cassie, session, [table]),
        // The rows that reference the column are compared with its new values.
        AlterTableOperation::AlterColumnType { .. } => {
            let children = cassie.catalog.referencing_tables(table);
            let children = children.iter().map(|child| child.name.as_str());
            record(cassie, session, std::iter::once(table).chain(children))
        }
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

/// Records the new view `metadata`, also one without rows that is refreshed
/// later, before its sources are read. COMMIT then compares the sources.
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

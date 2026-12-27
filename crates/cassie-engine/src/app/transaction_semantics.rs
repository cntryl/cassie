use crate::catalog::{Catalog, IndexKind};
use crate::sql::ast::{CreateIndexStatement, QueryStatement, StatementFamily};

use super::{Cassie, CassieSession};
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;

pub(crate) fn ensure_supported_transaction_semantics(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &QueryStatement,
) -> Result<(), CassieError> {
    if !read_only_control(statement) {
        session.ensure_transaction_writable()?;
    }
    if !session.is_transaction_active() {
        return Ok(());
    }

    if matches!(statement, QueryStatement::Copy(_)) {
        return reject_active_transaction_statement(
            session,
            "COPY is not supported inside an active transaction",
        );
    }

    if matches!(
        statement,
        QueryStatement::GrantDatabaseConnect(_) | QueryStatement::RevokeDatabaseConnect(_)
    ) {
        session.mark_transaction_failed();
        return Err(CassieError::Transaction {
            kind: TransactionErrorKind::ActiveTransaction,
            message: "GRANT and REVOKE are not supported inside an explicit transaction".to_owned(),
        });
    }

    if statement.family() != StatementFamily::Runtime
        // The statement of the procedure is checked when it runs.
        && !matches!(statement, QueryStatement::CallProcedure(_))
        && !transactional_ddl_supported(&cassie.catalog, statement)
        && !matches!(statement, QueryStatement::CreateIndex(index)
            if index.kind == IndexKind::Column && supports_column_index(cassie, session, index))
    {
        return Err(refused_in_transaction(session, statement));
    }

    Ok(())
}

/// The error for a statement that has no form inside a transaction.
fn refused_in_transaction(session: &CassieSession, statement: &QueryStatement) -> CassieError {
    session.mark_transaction_failed();
    let name = match statement {
        // PostgreSQL refuses these too.
        QueryStatement::CreateDatabase(_) | QueryStatement::DropDatabase(_) => {
            let action = if matches!(statement, QueryStatement::CreateDatabase(_)) {
                "CREATE"
            } else {
                "DROP"
            };
            return CassieError::Transaction {
                kind: TransactionErrorKind::ActiveTransaction,
                message: format!("{action} DATABASE cannot run inside a transaction block"),
            };
        }
        QueryStatement::CreateRole(_) => "CREATE ROLE",
        QueryStatement::AlterRole(_) => "ALTER ROLE",
        QueryStatement::DropRole(_) => "DROP ROLE",
        QueryStatement::CreateFunction(_) => "CREATE FUNCTION",
        QueryStatement::DropFunction(_) => "DROP FUNCTION",
        QueryStatement::CreateProcedure(_) => "CREATE PROCEDURE",
        QueryStatement::DropProcedure(_) => "DROP PROCEDURE",
        QueryStatement::CreateIndex(_) => "CREATE INDEX of this kind",
        QueryStatement::DropIndex(_) => "DROP INDEX of this kind",
        QueryStatement::AlterIndex(_) => "this form of ALTER INDEX",
        _ => "this DDL or catalog operation",
    };
    CassieError::Unsupported(format!(
        "{name} is not supported inside an active transaction"
    ))
}

fn supports_column_index(
    cassie: &Cassie,
    session: &CassieSession,
    index: &CreateIndexStatement,
) -> bool {
    if session.is_statement_transaction() {
        return false;
    }
    let Some(catalog) = session.transaction_catalog_overlay() else {
        return false;
    };
    let context = cassie.binding_context_using_catalog(Some(session), &catalog);
    let Ok(table) = crate::sql::binder::resolve_relation_path(&index.table, &catalog, &context)
    else {
        return false;
    };
    let Some(table) = catalog.get_collection(&table) else {
        return false;
    };
    if table.storage_mode.uses_column_store_storage() || table.storage_id == 0 {
        return false;
    }
    // Compare identities across the owning catalog, since a rebuild can reuse
    // the old name and RENAME can hide an existing identity under a new name.
    session.with_catalog_publication_base(|base, _, _| {
        base.is_some_and(|base| !base.contains_collection_storage_id(table.storage_id))
    })
}

pub(crate) fn transactional_ddl_supported(catalog: &Catalog, statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::CreateTable(_)
        | QueryStatement::DropTable(_)
        | QueryStatement::AlterTable(_)
        | QueryStatement::CreateSequence(_)
        | QueryStatement::AlterSequence(_)
        | QueryStatement::DropSequence(_)
        | QueryStatement::CreateSchema(_)
        | QueryStatement::DropSchema(_)
        | QueryStatement::AlterSchema(_)
        | QueryStatement::CommentOn(_)
        | QueryStatement::Extension(_)
        | QueryStatement::Type(_)
        | QueryStatement::PropertyGraph(_)
        | QueryStatement::CreateView(_)
        | QueryStatement::DropView(_)
        | QueryStatement::CreateMaterializedView(_)
        | QueryStatement::RefreshMaterializedView(_)
        | QueryStatement::DropMaterializedView(_)
        | QueryStatement::RenameMaterializedView(_) => true,
        QueryStatement::AlterIndex(index) => matches!(
            index.operation,
            crate::sql::ast::AlterIndexOperation::Rename { .. }
        ),
        QueryStatement::CreateIndex(index) => index.kind == crate::catalog::IndexKind::Scalar,
        QueryStatement::DropIndex(index) => catalog
            .all_indexes_snapshot()
            .into_iter()
            .find(|stored| {
                crate::catalog::name_matches(&stored.name, &index.name)
                    && (index.table.is_empty()
                        || crate::catalog::name_matches(&stored.collection, &index.table))
            })
            .is_none_or(|stored| stored.kind == crate::catalog::IndexKind::Scalar),
        _ => false,
    }
}

#[doc(hidden)]
#[must_use]
pub fn implicit_ddl_supported(catalog: &Catalog, statement: &QueryStatement) -> bool {
    !matches!(statement, QueryStatement::DropIndex(_))
        && transactional_ddl_supported(catalog, statement)
}

fn reject_active_transaction_statement(
    session: &CassieSession,
    message: &str,
) -> Result<(), CassieError> {
    session.mark_transaction_failed();
    Err(CassieError::Unsupported(message.to_string()))
}

fn read_only_control(statement: &QueryStatement) -> bool {
    match statement {
        // A data-modifying WITH query needs a writable transaction.
        QueryStatement::Select(select) => !select
            .ctes
            .iter()
            .any(crate::sql::binder::cte_bodies::cte_is_modifying),
        QueryStatement::Show(_)
        | QueryStatement::Set(_)
        | QueryStatement::Transaction(_)
        | QueryStatement::SessionObject(_)
        | QueryStatement::CallProcedure(_) => true,
        QueryStatement::Explain(explain) => {
            !explain.analyze || read_only_control(&explain.statement.statement)
        }
        _ => false,
    }
}

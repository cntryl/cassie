//! Whether every relation of one statement reads the statement's pinned snapshot.

use crate::app::StatementReadControls;
use crate::sql::ast::TransactionIsolation;

use super::source::SourceExecutionEnv;
use super::QueryError;

/// Readers opened per relation agree only on the statement snapshot. Staged
/// writes, catalog overlays and transaction snapshots read elsewhere.
pub(super) fn covers<'c>(
    env: &SourceExecutionEnv<'_>,
    collections: impl IntoIterator<Item = &'c str>,
) -> Result<bool, QueryError> {
    let Some(owner) = env.controls.statement_read() else {
        return Ok(false);
    };
    let mut collections = collections.into_iter();
    let Some(database) = collections
        .next()
        .and_then(crate::catalog::relation_database_name)
    else {
        return Ok(false);
    };
    if collections.any(|collection| {
        crate::catalog::relation_database_name(collection).as_deref() != Some(&database)
    }) {
        return Ok(false);
    }
    if let Some(session) = env.session {
        if session.transaction_catalog_overlay().is_some()
            || matches!(
                session.transaction_characteristics().0,
                Some(TransactionIsolation::RepeatableRead | TransactionIsolation::Serializable)
            )
            || session.transaction_storage_overlay()?.lock().has_changes()
        {
            return Ok(false);
        }
    }
    env.cassie.check_storage_recovery_required()?;
    Ok(owner.matches_current_family(&env.cassie.midge, &database)?)
}

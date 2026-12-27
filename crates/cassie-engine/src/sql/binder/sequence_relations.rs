//! A sequence read as a relation, `SELECT last_value FROM sq`, and the writes
//! that it refuses (#2288).

use super::{bind_select, resolve_relation_path, BindingContext, Catalog, CteScope};
use crate::sql::ast::{IdentifierPath, QuerySource, QueryStatement};
use cassie_runtime::CassieError;

/// The stored name of the sequence that `name` means.
pub(crate) fn sequence_named(
    name: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<String> {
    let resolved =
        super::schema_sequences::resolve_sequence_name(name, catalog, context).ok()??;
    catalog
        .get_sequence(&resolved)
        .map(|sequence| sequence.name)
}

/// What a `FROM` item reads when no relation has its name: the state of the
/// sequence that the name means, as a derived table named after the sequence.
/// It is read when the query runs. Without such a sequence `error` stands.
pub(super) fn source_or(
    error: CassieError,
    name: &IdentifierPath,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<QuerySource, CassieError> {
    let Some(sequence) = sequence_named(name, catalog, context) else {
        return Err(error);
    };
    let parsed = crate::sql::parser::parse_statement(&format!(
        "SELECT last_value, log_cnt, is_called FROM pg_catalog.cassie_sequence_state \
         WHERE relation_name = '{}'",
        sequence.replace('\'', "''")
    ))
    .map_err(|error| CassieError::InvalidQuery(error.to_string()))?;
    let QueryStatement::Select(select) = parsed.statement else {
        return Err(CassieError::InvalidQuery(
            "a sequence reads as a query".into(),
        ));
    };
    Ok(QuerySource::Subquery {
        alias: crate::catalog::local_name(&sequence),
        select: Box::new(bind_select(*select, catalog, scope, context)?),
        lateral: false,
    })
}

/// The relation that a write names. A sequence takes no write.
pub(super) fn written_relation(
    name: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    resolve_relation_path(name, catalog, context).map_err(|error| {
        refused(error, name, catalog, context, |sequence| {
            format!("cannot change sequence \"{sequence}\"")
        })
    })
}

/// The relation that `TRUNCATE` names, which has to be a table.
pub(super) fn truncated_relation(
    name: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    resolve_relation_path(name, catalog, context).map_err(|error| {
        refused(error, name, catalog, context, |sequence| {
            format!("\"{sequence}\" is not a table")
        })
    })
}

/// Resolves a table or view that `LOCK TABLE` names.
pub(crate) fn lockable_relation(
    name: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let resolved = truncated_relation(name, catalog, context)?;
    if catalog.relation_exists(&resolved) || super::virtual_views::schema(&resolved).is_some() {
        Ok(())
    } else {
        Err(CassieError::CollectionNotFound(resolved))
    }
}

/// `error`, or `42809` when `name` found no relation because it is a sequence.
fn refused(
    error: CassieError,
    name: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
    message: impl FnOnce(&str) -> String,
) -> CassieError {
    match sequence_named(name, catalog, context) {
        Some(sequence) => cassie_runtime::DiagnosticError::new(
            "42809",
            message(&crate::catalog::local_name(&sequence)),
        )
        .into(),
        None => error,
    }
}

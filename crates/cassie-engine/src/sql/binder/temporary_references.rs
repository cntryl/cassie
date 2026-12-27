//! What may refer to a temporary table: only what ends with it.

use crate::catalog::{is_temporary_schema, relation_schema_name, Catalog, FieldConstraint};
use crate::sql::ast::SelectStatement;
use cassie_binder::BindingContext;
use cassie_runtime::{CassieError, DiagnosticError};

/// Refuses a foreign key between a temporary and a permanent table.
pub(super) fn check_key(table: &str, constraint: &FieldConstraint) -> Result<(), CassieError> {
    let Some(referenced) = &constraint.references_table else {
        return Ok(());
    };
    let is_temporary = |name: &str| is_temporary_schema(&relation_schema_name(name));
    let kind = match (is_temporary(table), is_temporary(referenced)) {
        (true, false) => "temporary",
        (false, true) => "permanent",
        _ => return Ok(()),
    };
    let message = format!("constraints on {kind} tables may reference only {kind} tables");
    Err(DiagnosticError::new("42P16", message).into())
}

/// Refuses a view over a temporary table. PostgreSQL makes such a view temporary.
pub(in crate::sql::binder) fn check_view(
    query: &SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let reads_temporary = super::super::select_referenced_relations(query)
        .iter()
        .filter_map(|name| super::super::resolve_relation_name(name, catalog, context).ok())
        .any(|name| is_temporary_schema(&relation_schema_name(&name)));
    if reads_temporary {
        return Err(CassieError::Unsupported(
            "a view over a temporary table is not supported".to_owned(),
        ));
    }
    Ok(())
}

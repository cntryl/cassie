use crate::catalog::{is_reserved_namespace, local_name, Catalog};
use crate::sql::ast::CreateSchemaStatement;
use cassie_runtime::CassieError;

use super::{normalize_schema_name, BindingContext};

pub(in crate::sql::binder) fn bind_create_schema(
    mut statement: CreateSchemaStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<CreateSchemaStatement, CassieError> {
    let schema = normalize_schema_name(statement.schema.trim(), context)?;
    if schema.is_empty() {
        return Err(CassieError::Planner("CREATE SCHEMA requires a name".into()));
    }
    let local_schema = local_name(&schema);
    let existing_public_noop = statement.if_not_exists
        && local_schema.eq_ignore_ascii_case("public")
        && catalog.namespace_exists(&schema);
    if is_reserved_namespace(&local_schema) && !existing_public_noop {
        return Err(CassieError::Unsupported(format!(
            "namespace '{schema}' is reserved"
        )));
    }
    if !statement.if_not_exists && catalog.namespace_exists(&schema) {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "42P06",
            format!("namespace '{schema}' already exists"),
        )));
    }
    statement.schema = schema;
    Ok(statement)
}

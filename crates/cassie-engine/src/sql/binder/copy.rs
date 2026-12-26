//! Resolves the table and the columns of `COPY`.
use super::{resolve_relation_name, BindingContext, Catalog, CopyStatement};
use cassie_runtime::CassieError;

pub(super) fn bind_copy(
    mut statement: CopyStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<CopyStatement, CassieError> {
    statement.table = resolve_relation_name(statement.table.trim(), catalog, context)?;
    if statement.table.is_empty() {
        return Err(CassieError::Planner("COPY requires a target table".into()));
    }
    let schema = catalog.get_schema(&statement.table).ok_or_else(|| {
        CassieError::Planner(format!("collection '{}' not found", statement.table))
    })?;

    if statement.columns.is_empty() {
        return Ok(statement);
    }

    for column in &mut statement.columns {
        *column = column.trim().to_string();
        if column.is_empty() {
            return Err(CassieError::Planner(
                "COPY column list cannot include empty columns".into(),
            ));
        }
        if crate::types::row_identity::is_identity_reference(column, schema.declares_id()) {
            continue;
        }
        if let Some(field) = schema.fields.iter().find(|field| {
            crate::sql::ColumnIdentifierPath::reference_matches_stored(column, &field.name)
        }) {
            column.clone_from(&field.name);
            continue;
        }
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "42703",
            format!(
                "COPY target column '{column}' does not exist in '{}'",
                statement.table
            ),
        )));
    }

    Ok(statement)
}

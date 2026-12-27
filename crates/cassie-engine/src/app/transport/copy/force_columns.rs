//! `FORCE_NULL` and `FORCE_NOT_NULL` column-list validation.

use super::{CopyColumn, CopyForceSelection, CopyStatement};
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "force_columns_tests.rs"]
mod tests;

pub(super) fn validate_force_columns(
    catalog: &crate::catalog::Catalog,
    statement: &CopyStatement,
    fields: &[cassie_catalog::FieldMeta],
    selection: &CopyForceSelection,
    option: &str,
) -> Result<(), CassieError> {
    let CopyForceSelection::Columns(names) = selection else {
        return Ok(());
    };
    let columns = crate::app::copy_columns(catalog, statement, fields)?;
    for name in names {
        let copied = columns.iter().any(|column| match column {
            CopyColumn::Field(field) => field.name == *name,
            CopyColumn::RowId => name == "id" || name == "_id",
        });
        if copied {
            continue;
        }
        let exists = fields.iter().any(|field| field.name == *name)
            || crate::types::row_identity::declares_id(fields.iter().map(|f| f.name.as_str()))
                && (name == "id" || name == "_id");
        let (code, message) = if exists {
            (
                "42P10",
                format!("{option} column \"{name}\" not referenced by COPY"),
            )
        } else {
            (
                "42703",
                format!(
                    "column \"{name}\" of relation \"{}\" does not exist",
                    statement
                        .table
                        .rsplit('.')
                        .next()
                        .unwrap_or(&statement.table)
                ),
            )
        };
        return Err(cassie_runtime::DiagnosticError::new(code, message).into());
    }
    Ok(())
}

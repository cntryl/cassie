//! `ALTER TABLE` of a generated column and of the columns that it reads.

use super::{Cassie, QueryError};
use crate::catalog::{local_name, FieldConstraint};
use crate::sql::ast::{AlterTableOperation, IdentityAlteration};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::DiagnosticError;

/// The generated columns of `table` that read `field`.
pub(super) fn dependents(cassie: &Cassie, table: &str, field: &str) -> Vec<String> {
    let reads = |constraint: &FieldConstraint| {
        constraint
            .generated
            .as_ref()
            .is_some_and(|rule| rule.expression_reads(field))
    };
    cassie
        .catalog
        .get_constraints(table)
        .into_iter()
        .filter(reads)
        .map(|constraint| constraint.field)
        .collect()
}

fn is_generated(cassie: &Cassie, table: &str, field: &str) -> bool {
    crate::app::generated_columns::names(&cassie.catalog, table)
        .iter()
        .any(|name| ColumnIdentifierPath::same_stored_field(name, field))
}

/// Refuses what would leave a generated column with other values than those of
/// its expression.
pub(super) fn validate(
    cassie: &Cassie,
    table: &str,
    operation: &AlterTableOperation,
) -> Result<(), QueryError> {
    let relation = local_name(table);
    match operation {
        AlterTableOperation::AlterColumnType { field, .. } => {
            if let Some(dependent) = dependents(cassie, table, field).first() {
                return Err(refused(
                    DiagnosticError::new(
                        "0A000",
                        "cannot alter type of a column used by a generated column",
                    )
                    .with_detail(format!(
                        "Column \"{field}\" is used by generated column \"{dependent}\"."
                    )),
                ));
            }
            if is_generated(cassie, table, field) {
                return Err(refused(
                    DiagnosticError::new(
                        "0A000",
                        format!("cannot alter the type of generated column \"{field}\""),
                    )
                    .with_hint("Drop the column and add it again with the new type."),
                ));
            }
        }
        AlterTableOperation::AlterColumnSetDefault { field, .. }
        | AlterTableOperation::AlterColumnDropDefault { field }
            if is_generated(cassie, table, field) =>
        {
            let error = DiagnosticError::new(
                "42601",
                format!("column \"{field}\" of relation \"{relation}\" is a generated column"),
            );
            return Err(refused(
                if matches!(
                    operation,
                    AlterTableOperation::AlterColumnDropDefault { .. }
                ) {
                    error.with_hint("Use ALTER TABLE ... ALTER COLUMN ... DROP EXPRESSION instead.")
                } else {
                    error
                },
            ));
        }
        AlterTableOperation::AlterColumnIdentity {
            field,
            action: IdentityAlteration::Add { .. },
        } if is_generated(cassie, table, field) => {
            return Err(refused(DiagnosticError::new(
                "55000",
                format!(
                    "column \"{field}\" of relation \"{relation}\" already has a default value"
                ),
            )));
        }
        _ => {}
    }
    Ok(())
}

/// Drops the generated columns that read `field` before it is dropped, or
/// refuses that without `CASCADE`.
pub(super) fn drop_dependents(
    cassie: &Cassie,
    table: &str,
    field: &str,
    cascade: bool,
) -> Result<(), QueryError> {
    let dependents = dependents(cassie, table, field);
    let relation = local_name(table);
    if let Some(dependent) = dependents.first().filter(|_| !cascade) {
        return Err(refused(
            DiagnosticError::new(
                "2BP01",
                format!(
                    "cannot drop column {field} of table {relation} because other objects depend on it"
                ),
            )
            .with_detail(format!(
                "column {dependent} of table {relation} depends on column {field} of table {relation}"
            ))
            .with_hint("Use DROP ... CASCADE to drop the dependent objects too."),
        ));
    }
    for dependent in dependents {
        super::schema_command::alter_table_drop_column(
            cassie,
            table,
            &AlterTableOperation::DropColumn {
                field: dependent,
                cascade: true,
                if_exists: false,
            },
        )?;
    }
    Ok(())
}

/// `ALTER COLUMN ... DROP EXPRESSION`: the column keeps its values.
pub(super) fn drop_expression(
    cassie: &Cassie,
    table: &str,
    field: &str,
    if_exists: bool,
) -> Result<(), QueryError> {
    if !is_generated(cassie, table, field) {
        if if_exists {
            return Ok(());
        }
        return Err(refused(DiagnosticError::new(
            "55000",
            format!(
                "column \"{field}\" of relation \"{}\" is not a generated column",
                local_name(table)
            ),
        )));
    }
    super::sequence_command::mutate_field_constraint(cassie, table, field, |constraint| {
        constraint.generated = None;
        constraint.definition_semantics_version = constraint.definition_semantics_version.min(1);
    })
}

fn refused(error: DiagnosticError) -> QueryError {
    QueryError::Cassie(error.into())
}

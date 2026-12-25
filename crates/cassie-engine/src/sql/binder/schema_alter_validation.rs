//! Checks the actions of `ALTER TABLE` against the table before they run.
use super::{
    resolve_default_sequence, validate_alter_column_operation, AlterTableOperation, BindingContext,
    Catalog, HashSet,
};
use cassie_runtime::CassieError;

pub(in crate::sql::binder) fn validate_alter_schema(
    table: &str,
    operation: &AlterTableOperation,
    existing_fields: &HashSet<String>,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    match operation {
        AlterTableOperation::Multiple { operations } => {
            for operation in operations {
                validate_alter_schema(table, operation, existing_fields, catalog)?;
            }
        }
        AlterTableOperation::AddColumn { field, .. } => {
            // A column whose backfill is still journaled is retried, not duplicated.
            let backfill_pending = catalog.has_maintenance_debt(
                table,
                &crate::catalog::MaintenanceDebtMeta::add_column_backfill_artifact(field),
            );
            if !backfill_pending {
                validate_alter_add_column(table, field, existing_fields)?;
            }
        }
        AlterTableOperation::AddConstraint { constraints } => {
            validate_alter_add_constraints(table, constraints, existing_fields)?;
        }
        AlterTableOperation::AddUniqueConstraintUsingIndex {
            constraint_name,
            index_name,
        } => {
            if constraint_name
                .as_ref()
                .is_some_and(|name| name.trim().is_empty())
                || index_name.trim().is_empty()
            {
                return Err(CassieError::Planner(
                    "UNIQUE USING INDEX requires a valid index name".into(),
                ));
            }
        }
        AlterTableOperation::DropConstraint { name, .. } => {
            if name.trim().is_empty() {
                return Err(CassieError::Planner(
                    "ALTER TABLE DROP CONSTRAINT requires a constraint name".into(),
                ));
            }
        }
        AlterTableOperation::DropColumn {
            field, if_exists, ..
        } => {
            validate_alter_drop_column(table, field, *if_exists, existing_fields)?;
        }
        AlterTableOperation::RenameColumn { from, to } => {
            validate_alter_rename_column(table, from, to, existing_fields)?;
        }
        AlterTableOperation::RenameTo { table: target } => {
            let target = target.trim();
            if target.is_empty() {
                return Err(CassieError::Planner(
                    "ALTER TABLE RENAME TO requires a table name".into(),
                ));
            }
            if table.eq_ignore_ascii_case(target) {
                return Err(CassieError::Planner(
                    "ALTER TABLE cannot rename collection to same name".into(),
                ));
            }
        }
        AlterTableOperation::SetSchema { schema } => validate_alter_set_schema(schema)?,
        AlterTableOperation::SetAccessMethod { access_method } => {
            validate_alter_table_access_method(access_method)?;
        }
        AlterTableOperation::RenameConstraint { .. } => {}
        AlterTableOperation::AlterColumnSetDefault { .. }
        | AlterTableOperation::AlterColumnDropDefault { .. }
        | AlterTableOperation::AlterColumnSetNotNull { .. }
        | AlterTableOperation::AlterColumnStorage { .. }
        | AlterTableOperation::AlterColumnDropNotNull { .. }
        | AlterTableOperation::AlterColumnIdentity { .. } => {
            validate_alter_column_operation(table, operation, existing_fields, catalog)?;
        }
        AlterTableOperation::AlterColumnType { field, .. } => {
            validate_alter_column_operation(table, operation, existing_fields, catalog)?;
            if field.trim().is_empty() {
                return Err(CassieError::Planner(
                    "ALTER TABLE ALTER COLUMN TYPE requires a field".to_string(),
                ));
            }
        }
    }

    Ok(())
}

fn validate_alter_rename_column(
    table: &str,
    from: &str,
    to: &str,
    existing_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let from = from.trim();
    let to = to.trim();
    if from.is_empty() {
        return Err(CassieError::Planner(
            "ALTER TABLE RENAME COLUMN requires a source field".into(),
        ));
    }
    if to.is_empty() {
        return Err(CassieError::Planner(
            "ALTER TABLE RENAME COLUMN requires a target field".into(),
        ));
    }
    if crate::types::row_identity::is_row_identity_column(to) {
        return Err(CassieError::Planner(
            "ALTER TABLE RENAME COLUMN cannot rename to reserved field '_id'".into(),
        ));
    }
    if crate::sql::ColumnIdentifierPath::reference_matches_stored(from, to) {
        return Err(CassieError::Planner(
            "ALTER TABLE cannot rename column to same name".into(),
        ));
    }
    if !existing_fields
        .iter()
        .any(|field| crate::sql::ColumnIdentifierPath::matches_stored_field(from, field))
    {
        return Err(undefined_column(format!(
            "ALTER TABLE '{table}' has no field '{from}'"
        )));
    }
    if existing_fields
        .iter()
        .any(|field| crate::sql::ColumnIdentifierPath::same_stored_field(field, to))
    {
        return Err(duplicate_column(format!(
            "cannot rename column to existing field '{to}' on collection '{table}'"
        )));
    }
    Ok(())
}

fn validate_alter_table_access_method(access_method: &str) -> Result<(), CassieError> {
    if matches!(access_method, "heap" | "columnar") {
        return Ok(());
    }
    Err(CassieError::Unsupported(format!(
        "unsupported ALTER TABLE access method '{access_method}'"
    )))
}

fn validate_alter_set_schema(schema: &str) -> Result<(), CassieError> {
    if schema.trim().is_empty() {
        return Err(CassieError::Planner(
            "ALTER TABLE SET SCHEMA requires a schema name".into(),
        ));
    }
    Ok(())
}

pub(in crate::sql::binder) fn requalify_alter_add_column_sequences(
    source_table: &str,
    bound_table: &str,
    field: &str,
    constraints: &mut [crate::catalog::FieldConstraint],
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let preserve_legacy_name = matches!(
        crate::catalog::parse_name(source_table.trim()).map_err(CassieError::Planner)?,
        crate::catalog::ParsedName::Unqualified(_)
    ) && crate::catalog::relation_schema_name(bound_table)
        .eq_ignore_ascii_case(crate::catalog::DEFAULT_SCHEMA)
        && context.keeps_bare_sequence_name(bound_table);
    for constraint in constraints {
        let Some(sequence) = constraint.default_sequence.as_deref() else {
            continue;
        };
        let sequence = if constraint.default_sequence_owned.is_owned() {
            let base = crate::catalog::serial_sequence_name(bound_table, field);
            let base = if preserve_legacy_name {
                crate::catalog::local_name(&base).clone()
            } else {
                base
            };
            std::iter::once(base.clone())
                .chain((1..u64::MAX).map(|suffix| format!("{base}{suffix}")))
                .find(|candidate| {
                    !catalog.sequence_exists(candidate)
                        && !catalog.relation_exists(candidate)
                        && !catalog.all_indexes_snapshot().iter().any(|index| {
                            crate::catalog::scope::derive_scoped_name(&index.collection, |_| {
                                crate::catalog::local_name(&index.name).clone()
                            })
                            .eq_ignore_ascii_case(candidate)
                        })
                })
                .unwrap_or(base)
        } else {
            resolve_default_sequence(sequence, bound_table, catalog, context)?
        };
        constraint.default_expression =
            Some(crate::catalog::canonical_nextval_expression(&sequence));
        constraint.default_sequence = Some(sequence);
    }
    Ok(())
}

/// `_id` is Cassie's permanently reserved internal document identity (see
/// `executor::scan::push_row_identity`); a field declared with that name
/// would be a dead column no query can ever reach.
pub(in crate::sql::binder) fn validate_not_internal_identity_field(
    name: &str,
) -> Result<(), CassieError> {
    if name == "_id" {
        return Err(CassieError::Planner(
            "field '_id' conflicts with Cassie's reserved internal document identity".into(),
        ));
    }
    Ok(())
}

fn validate_alter_add_column(
    table: &str,
    field: &str,
    existing_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let name = field.trim();
    if name.is_empty() {
        return Err(CassieError::Planner(
            "ALTER TABLE ADD COLUMN requires a field name".into(),
        ));
    }
    validate_not_internal_identity_field(name)?;
    if existing_fields
        .iter()
        .any(|field| crate::sql::ColumnIdentifierPath::same_stored_field(field, name))
    {
        return Err(duplicate_column(format!(
            "cannot add existing column '{name}' on collection '{table}'"
        )));
    }
    Ok(())
}

fn validate_alter_add_constraints(
    table: &str,
    constraints: &[crate::catalog::FieldConstraint],
    existing_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    if constraints.is_empty() {
        return Err(CassieError::Planner(
            "ALTER TABLE ADD CONSTRAINT requires a constraint".into(),
        ));
    }
    for constraint in constraints {
        let name = constraint.field.trim();
        if name.is_empty() {
            return Err(CassieError::Planner(
                "ALTER TABLE ADD CONSTRAINT requires a field".into(),
            ));
        }
        if !existing_fields
            .iter()
            .any(|field| crate::sql::ColumnIdentifierPath::matches_stored_field(name, field))
        {
            return Err(undefined_column(format!(
                "ALTER TABLE '{table}' has no field '{name}'"
            )));
        }
    }
    Ok(())
}

/// The error for a column that a table does not have.
pub(in crate::sql::binder) fn undefined_column(message: String) -> CassieError {
    cassie_runtime::DiagnosticError::new("42703", message).into()
}

fn duplicate_column(message: String) -> CassieError {
    cassie_runtime::DiagnosticError::new("42701", message).into()
}

fn validate_alter_drop_column(
    table: &str,
    field: &str,
    if_exists: bool,
    existing_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let name = field.trim();
    if name.is_empty() {
        return Err(CassieError::Planner(
            "ALTER TABLE DROP COLUMN requires a field name".into(),
        ));
    }
    // `_id` is the reserved internal identity and is never a user field.
    // `id` is an ordinary column when the table declares one, so it is
    // droppable like any other; when the table does not declare it, the
    // `existing_fields` check below reports it as unknown.
    if name == "_id" {
        return Err(CassieError::Planner(format!(
            "ALTER TABLE DROP COLUMN cannot remove reserved field '{name}'"
        )));
    }
    let exists = existing_fields
        .iter()
        .any(|field| crate::sql::ColumnIdentifierPath::matches_stored_field(name, field));
    if !exists && !if_exists {
        return Err(undefined_column(format!(
            "ALTER TABLE '{table}' has no field '{name}'"
        )));
    }
    Ok(())
}

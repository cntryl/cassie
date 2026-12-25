use super::command_output::empty as empty_command;
use super::{Cassie, QueryError};
use crate::catalog::DefaultSequenceOwnership;
use cassie_ddl::lifecycle::field_constraint_set;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

pub(super) fn create_sequence(
    cassie: &Cassie,
    statement: &crate::sql::ast::CreateSequenceStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if statement.if_not_exists && cassie.catalog.sequence_exists(&statement.name) {
        return empty_command("CREATE SEQUENCE", controls);
    }
    if cassie.catalog.sequence_exists(&statement.name) {
        return Err(QueryError::General(format!(
            "sequence '{}' already exists",
            statement.name
        )));
    }

    let parameters =
        crate::catalog::SequenceParameters::resolve(None, &statement.options, &statement.data_type)
            .map_err(|error| QueryError::Cassie(error.into()))?;
    let mut metadata = crate::catalog::SequenceMeta::with_parameters(&statement.name, parameters);
    metadata.persistence = statement.persistence;
    metadata.owned_by = sequence_owner(statement.owned_by.as_ref());
    let mut metadata = canonicalize_sequence_metadata(cassie, metadata);
    let output = empty_command("CREATE SEQUENCE", controls)?;
    metadata.object_id = cassie
        .midge
        .allocate_object_id()
        .map_err(QueryError::from)?;
    cassie
        .midge
        .put_sequence(&metadata)
        .map_err(QueryError::from)?;
    cassie.catalog.register_sequence(metadata);
    Ok(output)
}

/// `ALTER SEQUENCE`: re-resolves the options over the current parameters,
/// applies `RESTART`, ownership and persistence, and persists atomically.
pub(super) fn alter_sequence(
    cassie: &Cassie,
    statement: &crate::sql::ast::AlterSequenceStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if let Some(next) = statement.rename_to.as_deref() {
        let output = empty_command("ALTER SEQUENCE", controls)?;
        if statement.if_exists && !cassie.catalog.sequence_exists(&statement.name) {
            return Ok(output);
        }
        super::schema_command::schema_sequence_rename::rename_sequence(
            cassie,
            &statement.name,
            next,
        )?;
        return Ok(output);
    }
    if statement.if_exists && !cassie.catalog.sequence_exists(&statement.name) {
        return empty_command("ALTER SEQUENCE", controls);
    }
    let output = empty_command("ALTER SEQUENCE", controls)?;
    let serial_columns = if statement.owned_by.is_some() {
        super::sequence_default_dependents::serial_columns(cassie, &statement.name)?
    } else {
        Vec::new()
    };
    let ((), updated) = cassie
        .midge
        .update_sequence(&statement.name, |metadata| {
            let current = metadata.parameters();
            let parameters = crate::catalog::SequenceParameters::resolve(
                Some(&current),
                &statement.options,
                &current.data_type,
            )?;
            let mut cursor = metadata.cursor();
            if let Some(restart) = statement.options.restart {
                cursor.restart(&parameters, restart)?;
            }
            metadata.set_parameters(parameters);
            metadata.set_cursor(cursor);
            if let Some(owned_by) = statement.owned_by.as_ref() {
                metadata.owned_by = sequence_owner(Some(owned_by)).map(|mut owner| {
                    owner.table = cassie.midge.canonical_collection_name(&owner.table);
                    owner
                });
            }
            if let Some(persistence) = statement.persistence {
                metadata.persistence = persistence;
            }
            Ok(())
        })
        .map_err(QueryError::from)?;
    cassie
        .catalog
        .register_sequence(canonicalize_sequence_metadata(cassie, updated));
    super::sequence_default_dependents::release_serial_ownership(cassie, &serial_columns)?;
    Ok(output)
}

/// An owned column sequence: identity options apply over the column type.
fn identity_sequence(
    name: &str,
    data_type: &crate::types::DataType,
    constraint: &crate::catalog::FieldConstraint,
) -> Result<crate::catalog::SequenceMeta, QueryError> {
    let options = constraint.identity_options.clone().unwrap_or_default();
    let parameters = crate::catalog::SequenceParameters::resolve(None, &options, data_type)
        .map_err(|error| QueryError::Cassie(error.into()))?;
    Ok(crate::catalog::SequenceMeta::with_parameters(
        name, parameters,
    ))
}

fn sequence_owner(
    owned_by: Option<&crate::sql::ast::SequenceOwnedBy>,
) -> Option<crate::catalog::SequenceOwner> {
    match owned_by {
        Some(crate::sql::ast::SequenceOwnedBy::Column { table, column }) => {
            Some(crate::catalog::SequenceOwner {
                table: table.clone(),
                // Ownership names the column exactly, without SQL quoting.
                column: crate::sql::ColumnIdentifierPath::parse(column)
                    .map_or_else(|_| column.clone(), |path| path.final_name().to_owned()),
            })
        }
        Some(crate::sql::ast::SequenceOwnedBy::None) | None => None,
    }
}

pub(super) fn drop_sequence(
    cassie: &Cassie,
    statement: &crate::sql::ast::DropSequenceStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let names = std::iter::once(&statement.name)
        .chain(&statement.additional_names)
        .filter(|name| !statement.if_exists || cassie.catalog.sequence_exists(name))
        .collect::<Vec<_>>();
    if let Some(missing) = names
        .iter()
        .find(|name| !cassie.catalog.sequence_exists(name))
    {
        return Err(QueryError::General(format!(
            "sequence '{missing}' does not exist"
        )));
    }

    for name in &names {
        super::sequence_default_dependents::resolve_for_sequence(cassie, name, statement.cascade)?;
    }
    let output = empty_command("DROP SEQUENCE", controls)?;
    for name in names {
        cassie
            .midge
            .delete_sequence(name)
            .map_err(QueryError::from)?;
        cassie.catalog.unregister_sequence(name);
    }
    Ok(output)
}

/// Whether the sequence a default names exists. The name is qualified the way
/// it will be stored first: a bare name would otherwise match a same-named
/// sequence in any other database.
fn stored_sequence_exists(cassie: &Cassie, sequence: &str) -> bool {
    cassie
        .catalog
        .sequence_exists(&cassie.midge.canonical_collection_name(sequence))
}

pub(super) fn prepare_create_table_sequences(
    cassie: &Cassie,
    statement: &crate::sql::ast::CreateTableStatement,
) -> Result<Vec<crate::catalog::SequenceMeta>, QueryError> {
    let mut created = Vec::new();
    for field in &statement.fields {
        for constraint in &field.constraints {
            let Some(sequence) = constraint.default_sequence.as_deref() else {
                continue;
            };
            if constraint.default_sequence_owned.is_owned() {
                if stored_sequence_exists(cassie, sequence) {
                    return Err(QueryError::Cassie(
                        cassie_runtime::DiagnosticError::new(
                            "42P07",
                            format!("sequence '{sequence}' already exists"),
                        )
                        .into(),
                    ));
                }
                let mut metadata = identity_sequence(sequence, &field.data_type, constraint)?;
                metadata.owned_by = Some(crate::catalog::SequenceOwner {
                    table: statement.table.to_string(),
                    column: field.name.clone(),
                });
                created.push(metadata);
            } else if !stored_sequence_exists(cassie, sequence) {
                return Err(QueryError::General(format!(
                    "sequence '{sequence}' does not exist"
                )));
            }
        }
    }
    Ok(created)
}

pub(super) fn prepare_add_column_sequences(
    cassie: &Cassie,
    owner: &crate::catalog::SequenceOwner,
    data_type: &crate::types::DataType,
    constraints: &[crate::catalog::FieldConstraint],
) -> Result<Vec<crate::catalog::SequenceMeta>, QueryError> {
    let mut created = Vec::new();
    for constraint in constraints {
        let Some(sequence) = constraint.default_sequence.as_deref() else {
            continue;
        };
        if constraint.default_sequence_owned.is_owned() {
            if stored_sequence_exists(cassie, sequence) {
                return Err(QueryError::Cassie(
                    cassie_runtime::DiagnosticError::new(
                        "42P07",
                        format!("sequence '{sequence}' already exists"),
                    )
                    .into(),
                ));
            }
            let mut metadata = identity_sequence(sequence, data_type, constraint)?;
            metadata.owned_by = Some(owner.clone());
            created.push(metadata);
        } else if !stored_sequence_exists(cassie, sequence) {
            return Err(QueryError::General(format!(
                "sequence '{sequence}' does not exist"
            )));
        }
    }
    Ok(created)
}

pub(super) fn persist_created_sequences(
    cassie: &Cassie,
    sequences: Vec<crate::catalog::SequenceMeta>,
) -> Result<(), QueryError> {
    store_created_sequences(cassie, prepare_created_sequences(cassie, sequences)?)
}

/// Stores and publishes `sequences`, which have their identity already.
pub(super) fn store_created_sequences(
    cassie: &Cassie,
    sequences: Vec<crate::catalog::SequenceMeta>,
) -> Result<(), QueryError> {
    for sequence in &sequences {
        cassie
            .midge
            .put_sequence(sequence)
            .map_err(QueryError::from)?;
    }
    for sequence in sequences {
        cassie.catalog.register_sequence(sequence.clone());
    }
    Ok(())
}

pub(super) fn prepare_created_sequences(
    cassie: &Cassie,
    sequences: Vec<crate::catalog::SequenceMeta>,
) -> Result<Vec<crate::catalog::SequenceMeta>, QueryError> {
    sequences
        .into_iter()
        .map(|mut sequence| {
            sequence.object_id = cassie
                .midge
                .allocate_object_id()
                .map_err(QueryError::from)?;
            Ok(canonicalize_sequence_metadata(cassie, sequence))
        })
        .collect()
}

pub(super) fn register_created_sequences(
    cassie: &Cassie,
    sequences: Vec<crate::catalog::SequenceMeta>,
) {
    for sequence in sequences {
        cassie.catalog.register_sequence(sequence);
    }
}

pub(super) fn canonicalize_sequence_metadata(
    cassie: &Cassie,
    mut sequence: crate::catalog::SequenceMeta,
) -> crate::catalog::SequenceMeta {
    sequence.name = cassie.midge.canonical_collection_name(&sequence.name);
    if let Some(owner) = sequence.owned_by.as_mut() {
        owner.table = cassie.midge.canonical_collection_name(&owner.table);
    }
    sequence
}

pub(super) fn alter_column_set_default(
    cassie: &Cassie,
    table: &str,
    field: &str,
    default_value: Option<serde_json::Value>,
    default_expression: Option<String>,
    default_sequence: Option<String>,
) -> Result<(), QueryError> {
    check_default_target(cassie, table, field, false)?;
    if let Some(sequence) = default_sequence.as_deref() {
        if !cassie.catalog.sequence_exists(sequence) {
            return Err(QueryError::General(format!(
                "sequence '{sequence}' does not exist"
            )));
        }
    }

    mutate_field_constraint(cassie, table, field, |constraint| {
        constraint.definition_semantics_version = 1;
        constraint.default_value = default_value;
        constraint.default_expression = default_expression;
        constraint.default_sequence = default_sequence;
        constraint.default_sequence_owned = DefaultSequenceOwnership::shared();
    })
}

pub(super) fn alter_column_drop_default(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    check_default_target(cassie, table, field, true)?;
    mutate_field_constraint(cassie, table, field, |constraint| {
        constraint.default_value = None;
        constraint.default_expression = None;
        constraint.default_sequence = None;
        constraint.default_sequence_owned = DefaultSequenceOwnership::shared();
    })
}

/// The identity sequence owns the column's default. Consult the current
/// declaration, including earlier operations in the same ALTER TABLE.
fn check_default_target(
    cassie: &Cassie,
    table: &str,
    field: &str,
    dropping: bool,
) -> Result<(), QueryError> {
    let identity = cassie
        .catalog
        .get_constraints(table)
        .iter()
        .any(|constraint| constraint.field == field && constraint.identity.is_some());
    if !identity {
        return Ok(());
    }
    let relation = crate::catalog::local_name(table);
    let mut error = cassie_runtime::DiagnosticError::new(
        "42601",
        format!("column \"{field}\" of relation \"{relation}\" is an identity column"),
    );
    if dropping {
        error = error.with_hint("Use ALTER TABLE ... ALTER COLUMN ... DROP IDENTITY instead.");
    }
    Err(QueryError::Cassie(error.into()))
}

pub(super) fn alter_column_set_not_null(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    for document in cassie
        .scan_documents_batched_for_session(session, table, 1024)
        .map_err(QueryError::from)?
        .into_iter()
        .flatten()
    {
        let value = document.payload.get(field);
        if value.is_none_or(serde_json::Value::is_null) {
            return Err(QueryError::Cassie(
                cassie_runtime::CassieError::NotNullViolation {
                    table: table.to_string(),
                    column: field.to_string(),
                    constraint: Some(crate::catalog::generated_constraint_name(
                        table, field, "NOT NULL",
                    )),
                },
            ));
        }
    }

    let existing = cassie.catalog.get_constraints(table);
    let mut constraints = existing.clone();
    field_constraint_set::mutate_field_constraint(&mut constraints, field, |constraint| {
        constraint.not_null = true;
        constraint.not_null_ownership = constraint.not_null_ownership.with_explicit();
    });
    super::schema_command::schema_constraint_helpers::assign_constraint_identities(
        cassie,
        table,
        &existing,
        &mut constraints,
    )?;
    cassie
        .midge
        .save_constraints(table, constraints.as_slice())
        .map_err(QueryError::from)?;
    cassie.catalog.register_constraints(table, constraints);
    Ok(())
}

pub(super) fn alter_column_drop_not_null(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    mutate_field_constraint(cassie, table, field, |constraint| {
        constraint.not_null = false;
        constraint.not_null_ownership = crate::catalog::NotNullOwnership::None;
        constraint.not_null_name = None;
        constraint.not_null_oid = None;
    })
}

pub(super) fn mutate_field_constraint(
    cassie: &Cassie,
    table: &str,
    field: &str,
    mutate: impl FnOnce(&mut crate::catalog::FieldConstraint),
) -> Result<(), QueryError> {
    let mut constraints = cassie.catalog.get_constraints(table);
    crate::sql::definition_guard::constraints(&constraints).map_err(QueryError::from)?;
    field_constraint_set::mutate_field_constraint(&mut constraints, field, mutate);
    cassie
        .midge
        .save_constraints(table, constraints.as_slice())
        .map_err(QueryError::from)?;
    cassie.catalog.register_constraints(table, constraints);
    Ok(())
}

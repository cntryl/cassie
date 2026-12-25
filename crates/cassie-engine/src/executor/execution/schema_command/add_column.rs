use super::{catalog, refresh_table_cardinality_stats, Cassie, QueryError};
use crate::app::CassieSession;
use crate::types::{DataType, FieldSchema};
use cassie_runtime::CassieError;

/// The column of an `ALTER TABLE ... ADD COLUMN`.
pub(super) struct NewColumn<'a> {
    pub(super) field: &'a str,
    pub(super) data_type: &'a DataType,
    pub(super) constraints: &'a [crate::catalog::FieldConstraint],
    pub(super) if_not_exists: bool,
}

struct AddColumnContext<'a> {
    session: Option<&'a CassieSession>,
    table: &'a str,
    column: &'a NewColumn<'a>,
    field_schema: FieldSchema,
    existing: bool,
    atomic_storage: bool,
    sequences: &'a [crate::catalog::SequenceMeta],
    default_value: Option<serde_json::Value>,
    per_row_values: std::collections::BTreeMap<String, serde_json::Value>,
}

pub(super) fn alter_table_add_column(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    column: &NewColumn<'_>,
) -> Result<(), QueryError> {
    let NewColumn {
        field,
        data_type,
        constraints,
        if_not_exists,
    } = *column;
    let field_schema = FieldSchema {
        name: field.to_string(),
        data_type: data_type.clone(),
        nullable: true,
    };
    let existing_field = cassie.catalog.get_schema(table).and_then(|schema| {
        schema.fields.into_iter().find(|existing| {
            crate::sql::ColumnIdentifierPath::same_stored_field(&existing.name, field)
        })
    });
    let existing = existing_field.is_some();
    let pending = if existing {
        cassie
            .midge
            .has_pending_field_add(table, field)
            .map_err(QueryError::from)?
    } else {
        false
    };
    if if_not_exists && existing && !pending {
        return Ok(());
    }

    reject_unverifiable_legacy_default(
        field,
        data_type,
        constraints,
        pending,
        existing_field.as_ref(),
    )?;

    let atomic_storage = session.is_none_or(|session| session.transaction_status() == "idle")
        && !cassie_storage::adapter::Midge::legacy_field_add_failure_injected();
    let sequences = super::super::sequence_command::prepare_add_column_sequences(
        cassie,
        table,
        field,
        data_type,
        constraints,
    )?;
    // A volatile default is evaluated once and backfilled like PostgreSQL.
    let default_value = constraints
        .iter()
        .find(|constraint| {
            crate::sql::ColumnIdentifierPath::same_stored_field(&constraint.field, field)
        })
        .and_then(|constraint| {
            constraint.default_value.clone().or_else(|| {
                constraint
                    .default_expression
                    .as_deref()
                    .and_then(|expression| {
                        crate::catalog::evaluate_volatile_default(
                            expression,
                            data_type,
                            &Cassie::statement_clock(session),
                        )
                    })
            })
        });
    let mut gated_collections = vec![table.to_string()];
    gated_collections.extend(
        constraints
            .iter()
            .filter_map(|constraint| constraint.references_table.clone()),
    );
    let sequences = if sequences.is_empty() {
        sequences
    } else {
        super::super::sequence_command::prepare_created_sequences(cassie, sequences)?
    };
    #[cfg(test)]
    tests::observe_before_add_column_gate();
    cassie
        .midge
        .with_collection_write_gates(&gated_collections, || {
            let (sequences, per_row_values) =
                prepare_owned_sequence_backfill(cassie, session, table, sequences, data_type)?;
            let context = AddColumnContext {
                session,
                table,
                column,
                field_schema,
                existing,
                atomic_storage,
                sequences: &sequences,
                default_value,
                per_row_values,
            };
            apply_add_column_under_gates(cassie, &context)
        })?;
    Ok(())
}

fn reject_unverifiable_legacy_default(
    field: &str,
    data_type: &DataType,
    constraints: &[crate::catalog::FieldConstraint],
    pending: bool,
    existing_field: Option<&cassie_catalog::FieldMeta>,
) -> Result<(), QueryError> {
    let unverifiable_legacy_default = constraints.iter().find_map(|constraint| {
        if !crate::sql::ColumnIdentifierPath::same_stored_field(&constraint.field, field)
        {
            return None;
        }
        if constraint.default_sequence.is_some() && !constraint.default_sequence_owned.is_owned() {
            return Some(
                "shared sequence identity cannot be recovered from the legacy record; restart Cassie to recover the recorded field/backfill, then reapply the intended default after recovery",
            );
        }
        constraint
            .default_expression
            .as_deref()
            .and_then(crate::catalog::parse_volatile_default_expression)
            .map(|_| {
                "legacy default expression identity cannot be verified; restart Cassie to recover the recorded default"
            })
    });
    if let Some(reason) = unverifiable_legacy_default.filter(|_| {
        pending && existing_field.is_some_and(|existing| existing.data_type == *data_type)
    }) {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "55000",
            format!("column '{field}' is durable with a pending backfill; {reason}"),
        ))
        .into());
    }
    Ok(())
}

/// The table's constraints with those of the added column, whose CHECKs and
/// foreign keys are named. The column's own records are left out of the naming,
/// so that a resumed statement gives them the names that it gave them before.
fn merged_column_constraints(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
) -> Result<Vec<crate::catalog::FieldConstraint>, QueryError> {
    let mut merged = cassie.catalog.get_constraints(context.table);
    let other_columns = merged
        .iter()
        .filter(|constraint| {
            !crate::sql::ColumnIdentifierPath::same_stored_field(
                &constraint.field,
                context.column.field,
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    // A CHECK stored for this column is this statement's own from an earlier
    // run. It is not kept beside the new ones.
    cassie_ddl::constraint_lifecycle::clear_checks_on_column(context.column.field, &mut merged);
    let mut additions = context.column.constraints.to_vec();
    super::schema_constraint_helpers::name_constraints(
        context.table,
        &other_columns,
        &mut additions,
    )?;
    super::schema_constraint_helpers::reject_constraint_relation_name_collisions(
        cassie,
        context.table,
        &other_columns,
        &additions,
    )?;
    super::schema_constraint_helpers::assign_constraint_identities(
        cassie,
        context.table,
        &other_columns,
        &mut additions,
    )?;
    crate::catalog::merge_constraint_set(&mut merged, additions);
    Ok(merged)
}

fn apply_add_column_under_gates(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
) -> Result<(), QueryError> {
    let NewColumn {
        data_type,
        constraints,
        if_not_exists,
        ..
    } = *context.column;
    let merged_constraints = merged_column_constraints(cassie, context)?;
    let default_value = cassie.domain_add_column_default(
        context.session,
        context.table,
        data_type,
        context.default_value.clone(),
    )?;
    let resumed = if context.existing {
        cassie
            .midge
            .resume_pending_field_add_matching(
                context.table,
                &context.field_schema,
                default_value.as_ref(),
            )
            .map_err(QueryError::from)?
    } else {
        false
    };
    if resumed {
        return finish_resumed_field_add(cassie, context, &merged_constraints);
    }
    if if_not_exists && context.existing {
        return Ok(());
    }
    let sequence_metadata = context.sequences.to_vec();
    add_column_to_storage(
        cassie,
        context.session,
        context.table,
        context.column,
        default_value,
        context.atomic_storage,
        &merged_constraints,
        &sequence_metadata,
        &context.per_row_values,
    )?;

    if context.atomic_storage {
        super::super::sequence_command::register_created_sequences(cassie, sequence_metadata);
        if !constraints.is_empty() {
            cassie
                .catalog
                .register_constraints(context.table, merged_constraints);
        }
        if let Err(error) = add_constraint_indexes(cassie, context) {
            // The column and its constraint are committed and enforced. Only
            // lookups by the column stay slow.
            tracing::warn!(table = %context.table, %error, "index of the added column was not built");
        }
        if let Err(error) = refresh_table_cardinality_stats(cassie, context.table) {
            cassie.catalog.clear_cardinality_stats(context.table);
            tracing::warn!(table = %context.table, %error, "cardinality refresh deferred after atomic ADD COLUMN");
        }
        Ok(())
    } else {
        super::super::sequence_command::persist_prepared_sequences(cassie, context.sequences)?;
        if !constraints.is_empty() {
            cassie
                .midge
                .save_constraints_with_unique_reservations(context.table, &merged_constraints)
                .map_err(|error| QueryError::General(error.to_string()))?;
            cassie
                .catalog
                .register_constraints(context.table, merged_constraints);
        }
        if !context.per_row_values.is_empty() {
            backfill_owned_sequence_values(cassie, context)?;
        }
        add_constraint_indexes(cassie, context)?;
        refresh_table_cardinality_stats(cassie, context.table)
    }
}

fn backfill_owned_sequence_values(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
) -> Result<(), QueryError> {
    let documents = cassie
        .scan_documents_batched_for_session(context.session, context.table, 1024)
        .map_err(QueryError::from)?;
    for document in documents.into_iter().flatten() {
        let Some(value) = context.per_row_values.get(&document.id) else {
            continue;
        };
        let mut payload = document.payload;
        payload
            .as_object_mut()
            .ok_or_else(|| QueryError::General("added column row is not an object".to_owned()))?
            .insert(context.column.field.to_owned(), value.clone());
        let payload = cassie
            .prepare_document_write_for_session(
                context.session,
                context.table,
                payload,
                false,
                Some(&document.id),
            )
            .map_err(QueryError::from)?;
        cassie
            .put_prepared_document_for_session(context.session, context.table, document.id, payload)
            .map_err(QueryError::from)?;
    }
    Ok(())
}

fn prepare_owned_sequence_backfill(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    mut sequences: Vec<crate::catalog::SequenceMeta>,
    data_type: &DataType,
) -> Result<
    (
        Vec<crate::catalog::SequenceMeta>,
        std::collections::BTreeMap<String, serde_json::Value>,
    ),
    QueryError,
> {
    if sequences.is_empty() {
        return Ok((sequences, std::collections::BTreeMap::new()));
    }
    let sequence = sequences.first_mut().expect("one owned sequence");
    let documents = cassie
        .scan_documents_batched_for_session(session, table, 1024)
        .map_err(QueryError::from)?;
    let mut values = std::collections::BTreeMap::new();
    for document in documents.into_iter().flatten() {
        let value = sequence
            .advance()
            .map_err(CassieError::from)
            .map_err(QueryError::from)?;
        let value = if matches!(
            data_type,
            DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
        ) {
            serde_json::Value::String(value.to_string())
        } else {
            serde_json::Value::Number(value.into())
        };
        values.insert(document.id, value);
    }
    Ok((sequences, values))
}

fn validate_added_column_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    constraints: &[crate::catalog::FieldConstraint],
    added: crate::app::AddedColumnDefault<'_>,
    per_row_values: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<(), QueryError> {
    if per_row_values.is_empty() {
        return cassie
            .validate_existing_rows_after_added_column(session, table, constraints, Some(added))
            .map_err(QueryError::from);
    }
    let schema = cassie.catalog.get_schema(table);
    for document in cassie
        .scan_documents_batched_for_session(session, table, 1024)
        .map_err(QueryError::from)?
        .into_iter()
        .flatten()
    {
        let Some(value) = per_row_values.get(&document.id) else {
            continue;
        };
        let mut payload = document.payload;
        payload
            .as_object_mut()
            .ok_or_else(|| QueryError::General("added column row is not an object".to_owned()))?
            .insert(added.field.to_owned(), value.clone());
        Cassie::validate_row_constraints_in(schema.as_ref(), table, &payload, constraints)?;
    }
    Ok(())
}

fn validate_added_column_foreign_keys(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    constraints: &[crate::catalog::FieldConstraint],
    added: Option<crate::app::AddedColumnDefault<'_>>,
    per_row_values: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<(), QueryError> {
    if per_row_values.is_empty() {
        return cassie
            .validate_existing_foreign_key_rows_after_added_column(
                session,
                table,
                constraints,
                added,
            )
            .map_err(QueryError::from);
    }
    let schema = cassie.catalog.get_schema(table);
    let mut references = crate::app::foreign_key_checks::ForeignKeyReferences::default();
    for document in cassie
        .scan_documents_batched_for_session(session, table, 1024)
        .map_err(QueryError::from)?
        .into_iter()
        .flatten()
    {
        let Some(value) = per_row_values.get(&document.id) else {
            continue;
        };
        let mut payload = document.payload;
        if let Some(object) = payload.as_object_mut() {
            object.insert(
                added.expect("serial added column").field.to_owned(),
                value.clone(),
            );
        }
        references.collect(table, constraints, &payload, schema.as_ref())?;
    }
    cassie
        .validate_foreign_key_references(session, table, &references)
        .map_err(QueryError::from)
}

/// Backs the constraints of the added column with an index, as they are when
/// the table is created with the column.
fn add_constraint_indexes(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
) -> Result<(), QueryError> {
    let mut indexes = Vec::new();
    for index in super::constraint_indexes(context.table, context.column.constraints) {
        // An index of the user keeps its name. The constraint holds without one.
        if cassie
            .midge
            .get_index(context.table, &index.name)
            .map_err(QueryError::from)?
            .is_none()
        {
            indexes.push(index);
        }
    }
    super::build_indexes_with_held_gate(cassie, &mut indexes)?;
    for index in indexes {
        cassie.catalog.register_index(index);
    }
    Ok(())
}

fn finish_resumed_field_add(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
    merged_constraints: &[crate::catalog::FieldConstraint],
) -> Result<(), QueryError> {
    cassie.catalog.unregister_maintenance_debt(
        context.table,
        &catalog::MaintenanceDebtMeta::add_column_backfill_artifact(context.column.field),
    );
    // Legacy pending records predate the atomic metadata bundle and contain no
    // constraint or sequence facts, so complete the original continuation.
    super::super::sequence_command::persist_prepared_sequences(cassie, context.sequences)?;
    if !context.column.constraints.is_empty() {
        cassie
            .midge
            .save_constraints_with_unique_reservations(context.table, merged_constraints)
            .map_err(QueryError::from)?;
        cassie
            .catalog
            .register_constraints(context.table, merged_constraints.to_vec());
    }
    if !context.per_row_values.is_empty() {
        backfill_owned_sequence_values(cassie, context)?;
    }
    add_constraint_indexes(cassie, context)?;
    refresh_table_cardinality_stats(cassie, context.table)
}

/// Adds the column after validating its backfill and constraints.
fn add_column_to_storage(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    column: &NewColumn<'_>,
    default_value: Option<serde_json::Value>,
    atomic_storage: bool,
    merged_constraints: &[crate::catalog::FieldConstraint],
    sequences: &[crate::catalog::SequenceMeta],
    per_row_values: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<(), QueryError> {
    let NewColumn {
        field,
        data_type,
        constraints,
        ..
    } = *column;
    // Existing rows receive the default, so validate the constraints
    // against that value before anything is committed.
    let backfilled = default_value.clone().unwrap_or(serde_json::Value::Null);
    let added = crate::app::AddedColumnDefault {
        field,
        value: &backfilled,
    };
    validate_added_column_rows(cassie, session, table, constraints, added, per_row_values)?;
    validate_added_column_foreign_keys(
        cassie,
        session,
        table,
        constraints,
        Some(added),
        per_row_values,
    )?;

    let field_schema = FieldSchema {
        name: field.to_string(),
        data_type: data_type.clone(),
        nullable: true,
    };
    if atomic_storage {
        cassie
            .midge
            .alter_collection_add_column_atomically_with_values(
                table,
                field_schema.clone(),
                default_value,
                (!per_row_values.is_empty()).then_some(per_row_values),
                merged_constraints,
                sequences,
            )
            .map_err(|error| QueryError::General(error.to_string()))?;
    } else {
        let altered = cassie.midge.alter_collection_add_column_with_default(
            table,
            field_schema.clone(),
            default_value,
        );
        // A transaction-local schema overlay is published by the session later.
        if altered.is_err()
            && cassie.midge.collection_schema(table).is_some_and(|schema| {
                schema
                    .fields
                    .iter()
                    .any(|entry| entry.name == field_schema.name)
            })
        {
            cassie.catalog.add_collection_field(
                table,
                field_schema.name.clone(),
                field_schema.data_type.clone(),
            );
            cassie
                .catalog
                .register_maintenance_debt(catalog::MaintenanceDebtMeta::new(
                    table,
                    catalog::MaintenanceDebtMeta::add_column_backfill_artifact(field),
                    0,
                    0,
                    altered.as_ref().err().map(ToString::to_string),
                ));
        }
        altered.map_err(|error| QueryError::General(error.to_string()))?;
    }
    cassie
        .catalog
        .add_collection_field(table, field_schema.name, field_schema.data_type);
    Ok(())
}

#[cfg(test)]
#[path = "add_column_tests.rs"]
mod tests;

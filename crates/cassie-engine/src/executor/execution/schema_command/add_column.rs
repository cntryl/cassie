use super::{catalog, refresh_table_cardinality_stats, Cassie, QueryError};
use crate::app::CassieSession;
use crate::types::{DataType, FieldSchema};
use cassie_runtime::CassieError;
use cassie_storage::adapter::AddedColumnValues;

#[path = "added_column_default.rs"]
mod added_column_default;
use added_column_default::AddedDefault;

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
    default: AddedDefault<'a>,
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

    let mut named = constraints.to_vec();
    super::constraint_names::merge_repeated_primary_key(table, &mut named);
    if !existing {
        super::constraint_names::name_created_keys(cassie, table, &mut named)?;
    }
    let constraints = named.as_slice();
    let column = &NewColumn {
        constraints,
        ..*column
    };
    let atomic_storage = session.is_none_or(|session| session.transaction_status() == "idle")
        && !cassie_storage::adapter::Midge::legacy_field_add_failure_injected();
    let sequences = super::super::sequence_command::prepare_add_column_sequences(
        cassie,
        &crate::catalog::SequenceOwner {
            table: table.to_string(),
            column: field.to_string(),
        },
        data_type,
        constraints,
    )?;
    let mut gated_collections = vec![table.to_string()];
    gated_collections.extend(
        constraints
            .iter()
            .filter_map(|constraint| constraint.references_table.clone()),
    );
    let context = AddColumnContext {
        session,
        table,
        column,
        field_schema,
        existing,
        atomic_storage,
        sequences: &sequences,
        default: AddedDefault::of_column(column, session),
    };
    #[cfg(test)]
    tests::observe_before_add_column_gate();
    cassie
        .midge
        .with_collection_write_gates(&gated_collections, || {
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
        &std::collections::BTreeSet::new(),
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
    let same_value = match &context.default {
        AddedDefault::Same(value) => cassie.domain_add_column_default(
            context.session,
            context.table,
            data_type,
            value.clone(),
        )?,
        AddedDefault::ByRow(_) => None,
    };
    let resumed = if context.existing {
        cassie
            .midge
            .resume_pending_field_add_matching(
                context.table,
                &context.field_schema,
                same_value.as_ref(),
            )
            .map_err(QueryError::from)?
    } else {
        false
    };
    if resumed {
        finish_resumed_field_add(cassie, context, &merged_constraints)?;
        return fill_staged_rows(context, &AddedColumnValues::Same(same_value));
    }
    if if_not_exists && context.existing {
        return Ok(());
    }
    let mut sequences = super::super::sequence_command::prepare_created_sequences(
        cassie,
        context.sequences.to_vec(),
    )?;
    let values = match &context.default {
        AddedDefault::Same(_) => AddedColumnValues::Same(same_value),
        AddedDefault::ByRow(default) => default.values(
            cassie,
            context.session,
            context.table,
            context.column,
            &mut sequences,
        )?,
    };
    add_column_to_storage(cassie, context, &values, &merged_constraints, &sequences)?;
    record_drawn_values(context.session, &sequences);

    if context.atomic_storage {
        super::super::sequence_command::register_created_sequences(cassie, sequences);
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
        super::super::sequence_command::store_created_sequences(cassie, sequences)?;
        if !constraints.is_empty() {
            cassie
                .midge
                .save_constraints_with_unique_reservations(context.table, &merged_constraints)
                .map_err(|error| QueryError::General(error.to_string()))?;
            cassie
                .catalog
                .register_constraints(context.table, merged_constraints);
        }
        add_constraint_indexes(cassie, context)?;
        fill_staged_rows(context, &values)?;
        refresh_table_cardinality_stats(cassie, context.table)
    }
}

/// Gives the rows that the transaction has staged their values, too.
fn fill_staged_rows(
    context: &AddColumnContext<'_>,
    values: &AddedColumnValues,
) -> Result<(), QueryError> {
    if let Some(session) = context.session {
        session.fill_added_column_in_staged_rows(context.table, context.column.field, values)?;
    }
    Ok(())
}

/// Lets `currval` and `lastval` see the values that the rows took from the
/// new `sequences`.
fn record_drawn_values(
    session: Option<&CassieSession>,
    sequences: &[crate::catalog::SequenceMeta],
) {
    let Some(session) = session else {
        return;
    };
    for sequence in sequences.iter().filter(|sequence| sequence.is_called) {
        if let Err(error) = session.record_sequence_value(
            &sequence.name,
            sequence.object_id,
            sequence.current_value,
            true,
        ) {
            // The column is stored with its values.
            tracing::warn!(sequence = %sequence.name, %error, "last value of the added column was not recorded");
        }
    }
}

/// Backs the constraints of the added column with an index, as they are when
/// the table is created with the column.
fn add_constraint_indexes(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
) -> Result<(), QueryError> {
    let mut indexes = Vec::new();
    for index in super::constraint_indexes(context.table, context.column.constraints) {
        cassie
            .midge
            .release_staged_index_name(context.table, &index.name)
            .map_err(QueryError::from)?;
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
    super::super::sequence_command::persist_created_sequences(cassie, context.sequences.to_vec())?;
    if !context.column.constraints.is_empty() {
        cassie
            .midge
            .save_constraints_with_unique_reservations(context.table, merged_constraints)
            .map_err(QueryError::from)?;
        cassie
            .catalog
            .register_constraints(context.table, merged_constraints.to_vec());
    }
    add_constraint_indexes(cassie, context)?;
    refresh_table_cardinality_stats(cassie, context.table)
}

/// Adds the column after validating its backfill and constraints.
fn add_column_to_storage(
    cassie: &Cassie,
    context: &AddColumnContext<'_>,
    values: &AddedColumnValues,
    merged_constraints: &[crate::catalog::FieldConstraint],
    sequences: &[crate::catalog::SequenceMeta],
) -> Result<(), QueryError> {
    let table = context.table;
    let NewColumn {
        field,
        data_type,
        constraints,
        ..
    } = *context.column;
    // The rows receive the default, so validate the constraints against their
    // values before anything is committed.
    let added = Some(crate::app::AddedColumnDefault {
        field,
        data_type,
        values,
    });
    let session = context.session;
    cassie.validate_existing_rows_after_added_column(session, table, constraints, added)?;
    cassie.validate_existing_foreign_key_rows_after_added_column(
        session,
        table,
        constraints,
        added,
    )?;

    let field_schema = context.field_schema.clone();
    if context.atomic_storage {
        cassie
            .midge
            .alter_collection_add_column_atomically(
                table,
                field_schema.clone(),
                values,
                merged_constraints,
                sequences,
            )
            .map_err(|error| QueryError::General(error.to_string()))?;
    } else {
        let altered = cassie.midge.alter_collection_add_column_with_values(
            table,
            field_schema.clone(),
            values,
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

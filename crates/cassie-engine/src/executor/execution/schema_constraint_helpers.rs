use cassie_ddl::constraint_lifecycle as ddl;

use super::{Cassie, QueryError};
use crate::catalog::FieldConstraint;

pub(super) fn name_composite_primary_key(table: &str, additions: &mut [FieldConstraint]) {
    ddl::assign_composite_primary_key_name(table, additions);
}

/// Names the CHECKs and foreign keys that a statement adds to `table`, and
/// refuses a declared name that is taken (`42710`).
pub(in crate::executor::execution) fn name_constraints(
    table: &str,
    existing: &[FieldConstraint],
    additions: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    crate::catalog::name_new_constraints(table, existing, additions).map_err(|name| {
        let relation = crate::catalog::local_name(table);
        cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
            "42710",
            format!("constraint \"{name}\" for relation \"{relation}\" already exists"),
        ))
        .into()
    })
}

/// Refuses a second UNIQUE constraint on a column (`0A000`): the record of the
/// column holds one, and a second would only rename it.
pub(super) fn reject_second_unique(
    table: &str,
    existing: &[FieldConstraint],
    additions: &[FieldConstraint],
) -> Result<(), QueryError> {
    for addition in additions
        .iter()
        .filter(|addition| addition.unique && !addition.primary_key)
    {
        let added = addition.unique_constraint_name(table);
        // A primary key column holds a UNIQUE constraint when one has a name.
        let held = existing
            .iter()
            .filter(|entry| {
                entry.unique
                    && (!entry.primary_key || entry.unique_name.is_some())
                    && crate::sql::ColumnIdentifierPath::same_stored_field(
                        &entry.field,
                        &addition.field,
                    )
            })
            .map(|entry| {
                entry.unique_name.clone().unwrap_or_else(|| {
                    crate::catalog::generated_constraint_name(table, &entry.field, "UNIQUE")
                })
            })
            .find(|held| !held.eq_ignore_ascii_case(&added));
        if let Some(held) = held {
            return Err(cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
                "0A000",
                format!(
                    "column \"{}\" already has the UNIQUE constraint \"{held}\": a second UNIQUE constraint on one column is not supported",
                    addition.field
                ),
            ))
            .into());
        }
    }
    Ok(())
}

pub(super) fn validate_constraint_index_attachment(
    cassie: &Cassie,
    table: &str,
    existing: &[FieldConstraint],
    additions: &mut [FieldConstraint],
) -> Result<Option<String>, QueryError> {
    let index_name = additions
        .iter()
        .find_map(|constraint| constraint.constraint_index_name.as_deref());
    let attached_index = index_name.and_then(|name| cassie.catalog.get_index(table, name));
    ddl::validate_constraint_index_attachment(table, existing, additions, attached_index.as_ref())
        .map_err(QueryError::General)
}

pub(super) fn alter_table_drop_constraint(
    cassie: &Cassie,
    table: &str,
    name: &str,
    if_exists: bool,
) -> Result<(), QueryError> {
    let plan = ddl::plan_constraint_drop(
        table,
        cassie.catalog.get_constraints(table),
        name,
        if_exists,
    )
    .map_err(QueryError::General)?;
    let Some(mut plan) = plan else {
        return Ok(());
    };
    super::schema_foreign_keys::reject_referenced_constraint_drop(
        cassie,
        table,
        name,
        &plan.constrained_unique_fields,
    )?;
    let removed_indexes =
        ddl::prune_constraint_metadata(table, &mut plan.remaining_constraints, plan.dropped_index);
    crate::executor::execution::property_graph_dependents::reject_unbacked_keys(
        cassie,
        table,
        &plan.remaining_constraints,
        &removed_indexes
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    )?;
    let released_unique_fields = ddl::unique_fields_without_constraints(
        &plan.remaining_constraints,
        plan.constrained_unique_fields,
    );
    cassie
        .midge
        .save_constraints_and_release_unique_reservations(
            table,
            &plan.remaining_constraints,
            &released_unique_fields,
        )
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .catalog
        .register_constraints(table, plan.remaining_constraints);

    for index in &removed_indexes {
        drop_constraint_index(cassie, table, index)?;
    }
    Ok(())
}

/// Builds the indexes that back new constraints, then saves the constraints with
/// the reservations of their values. A statement that cannot finish keeps
/// neither.
pub(super) fn publish_constraints(
    cassie: &Cassie,
    table: &str,
    constraints: &[FieldConstraint],
    indexes: &mut [crate::catalog::IndexMeta],
) -> Result<(), QueryError> {
    let mut added = Vec::new();
    for index in indexes.iter() {
        let existing = cassie
            .midge
            .get_index(table, &index.name)
            .map_err(QueryError::from)?;
        if existing.is_none() {
            added.push(index.name.clone());
        }
    }
    let published = super::build_indexes_with_held_gate(cassie, indexes).and_then(|()| {
        cassie
            .midge
            .save_constraints_with_unique_reservations(table, constraints)
            .map_err(QueryError::from)
    });
    if published.is_err() {
        cassie
            .midge
            .discard_failed_unique_constraint_publication(table)
            .map_err(QueryError::from)?;
        for name in &added {
            cassie
                .midge
                .discard_built_index(table, name)
                .map_err(QueryError::from)?;
        }
    }
    published
}

/// Drops the index that backed a dropped PRIMARY KEY or UNIQUE constraint, when it exists.
fn drop_constraint_index(cassie: &Cassie, table: &str, index: &str) -> Result<(), QueryError> {
    if cassie.catalog.get_index(table, index).is_none() {
        return Ok(());
    }
    cassie
        .midge
        .defer_drop_index(table, index, cassie.runtime.schema_epoch())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.unregister_index(table, index);
    Ok(())
}

/// Drops every multi-column UNIQUE constraint that includes `field` with the column.
pub(super) fn drop_composite_constraints_on_column(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    let constraints = cassie.catalog.get_constraints(table);
    for name in ddl::composite_constraints_on_field(field, &constraints) {
        alter_table_drop_constraint(cassie, table, &name, false)?;
    }
    Ok(())
}

/// Refuses to drop an index that backs a UNIQUE or PRIMARY KEY constraint.
pub(super) fn reject_constraint_index_drop(
    cassie: &Cassie,
    table: &str,
    index: &str,
) -> Result<(), QueryError> {
    if let Some(message) =
        ddl::constraint_index_drop_error(table, &cassie.catalog.get_constraints(table), index)
    {
        return Err(QueryError::Cassie(
            cassie_runtime::DiagnosticError::new("2BP01", message).into(),
        ));
    }
    Ok(())
}

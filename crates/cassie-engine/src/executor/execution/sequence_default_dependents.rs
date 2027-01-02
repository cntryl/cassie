//! Column defaults in other tables that reference a sequence (#826).
//!
//! `CREATE TABLE ... LIKE ... INCLUDING DEFAULTS` copies `nextval(...)`
//! defaults that keep referencing the source's sequence, as PostgreSQL does.
//! Like PostgreSQL, dropping that sequence, or the table that owns it, is
//! refused with `2BP01` while another table's default depends on it. `DROP
//! TABLE ... CASCADE` instead removes those defaults.
//!
//! A `SERIAL` column also owns its sequence, until `ALTER SEQUENCE ... OWNED BY`
//! gives that to the record of the sequence alone (#2174).
use super::schema_command::schema_namespace_command::object_in_schema;
use super::{Cassie, QueryError};
use crate::catalog::{name_matches, DefaultSequenceOwnership};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::DiagnosticError;

/// One column default in `table` that calls `nextval` on `sequence`.
pub(super) struct DefaultDependent {
    table: String,
    column: String,
    sequence: String,
}

/// Whether both names are the same relation. A name without its schema is in
/// `public` of the default database: a `SERIAL` column of an unqualified table
/// stores the name of its sequence that way.
pub(super) fn same_relation(cassie: &Cassie, left: &str, right: &str) -> bool {
    name_matches(
        &cassie.midge.canonical_collection_name(left),
        &cassie.midge.canonical_collection_name(right),
    )
}

/// Whether the two stored names mean one column.
fn same_column(left: &str, right: &str) -> bool {
    ColumnIdentifierPath::stored_field_key(left) == ColumnIdentifierPath::stored_field_key(right)
}

/// Sequences that are dropped together with `table`, or with `column` of it.
fn owned_sequences(cassie: &Cassie, table: &str, column: Option<&str>) -> Vec<String> {
    let dropped = |field: &str| column.is_none_or(|column| same_column(field, column));
    let from_defaults = cassie
        .catalog
        .get_constraints(table)
        .into_iter()
        .filter(|constraint| {
            constraint.default_sequence_owned.is_owned() && dropped(&constraint.field)
        })
        .filter_map(|constraint| constraint.default_sequence);
    let from_ownership = cassie
        .catalog
        .list_sequences()
        .into_iter()
        .filter(|sequence| {
            sequence.owned_by.as_ref().is_some_and(|owner| {
                same_relation(cassie, &owner.table, table) && dropped(&owner.column)
            })
        })
        .map(|sequence| sequence.name);
    from_defaults.chain(from_ownership).collect()
}

/// Defaults of tables outside `except_tables` that use any of `sequences`.
fn dependents(
    cassie: &Cassie,
    sequences: &[String],
    except_tables: &[&str],
) -> Vec<DefaultDependent> {
    let mut found = Vec::new();
    for collection in cassie.catalog.list_collections_canonical() {
        if except_tables
            .iter()
            .any(|table| name_matches(&collection.name, table))
        {
            continue;
        }
        for constraint in cassie.catalog.get_constraints(&collection.name) {
            let Some(used) = constraint.default_sequence.as_deref() else {
                continue;
            };
            if let Some(sequence) = sequences
                .iter()
                .find(|name| same_relation(cassie, name, used))
            {
                found.push(DefaultDependent {
                    table: collection.name.clone(),
                    column: constraint.field.clone(),
                    sequence: sequence.clone(),
                });
            }
        }
    }
    found
}

fn dependent_error(kind: &str, name: &str, dependents: &[DefaultDependent]) -> QueryError {
    let detail = dependents
        .iter()
        .map(|dependent| {
            format!(
                "default value for column {} of table {} depends on sequence {}",
                dependent.column, dependent.table, dependent.sequence
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    QueryError::Cassie(
        DiagnosticError::new(
            "2BP01",
            format!("cannot drop {kind} {name} because other objects depend on it"),
        )
        .with_detail(detail)
        .into(),
    )
}

/// Refuses `DROP SEQUENCE` of the sequence of an identity column, also with
/// `CASCADE`: the column cannot do without it.
fn require_no_identity(cassie: &Cassie, sequence: &str) -> Result<(), QueryError> {
    for collection in cassie.catalog.list_collections_canonical() {
        let constraints = cassie.catalog.get_constraints(&collection.name);
        let identity = constraints.iter().find(|constraint| {
            constraint.identity.is_some()
                && constraint
                    .default_sequence
                    .as_deref()
                    .is_some_and(|used| same_relation(cassie, used, sequence))
        });
        if let Some(constraint) = identity {
            let table = crate::catalog::local_name(&collection.name);
            return Err(QueryError::Cassie(
                DiagnosticError::new(
                    "2BP01",
                    format!(
                        "cannot drop sequence {sequence} because column {} of table {table} requires it",
                        constraint.field
                    ),
                )
                .into(),
            ));
        }
    }
    Ok(())
}

/// Refuses `DROP SEQUENCE` while a column default calls the sequence, and always
/// for an identity column. `CASCADE` removes the other defaults.
pub(super) fn resolve_for_sequence(
    cassie: &Cassie,
    sequence: &str,
    cascade: bool,
) -> Result<(), QueryError> {
    require_no_identity(cassie, sequence)?;
    let found = dependents(cassie, &[sequence.to_owned()], &[]);
    if found.is_empty() {
        Ok(())
    } else if cascade {
        drop_defaults(cassie, &found)
    } else {
        Err(dependent_error("sequence", sequence, &found))
    }
}

/// Handles other tables' defaults on the sequences a dropped `table` owns:
/// refuses without `CASCADE`, and removes those defaults with it. Tables in
/// `dropped_together` go away in the same statement and do not count.
pub(super) fn resolve_for_table(
    cassie: &Cassie,
    table: &str,
    cascade: bool,
    dropped_together: &[&str],
) -> Result<(), QueryError> {
    let mut excluded = vec![table];
    excluded.extend_from_slice(dropped_together);
    let found = dependents(cassie, &owned_sequences(cassie, table, None), &excluded);
    if found.is_empty() {
        return Ok(());
    }
    if !cascade {
        let display_name = table.rsplit('.').next().unwrap_or(table);
        return Err(dependent_error("table", display_name, &found));
    }
    drop_defaults(cassie, &found)
}

/// Removes the defaults of tables outside `schema` that draw from one of its
/// sequences, which a cascaded drop of the schema takes along.
pub(super) fn drop_outside_schema(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    let sequences = cassie
        .catalog
        .list_sequences()
        .into_iter()
        .map(|sequence| sequence.name)
        .filter(|name| object_in_schema(name, schema))
        .collect::<Vec<_>>();
    let mut found = dependents(cassie, &sequences, &[]);
    found.retain(|dependent| !object_in_schema(&dependent.table, schema));
    drop_defaults(cassie, &found)
}

/// Handles the other defaults on the sequences a dropped column owns, in this
/// table or another, as [`resolve_for_table`] does.
pub(super) fn resolve_for_column(
    cassie: &Cassie,
    table: &str,
    column: &str,
    cascade: bool,
) -> Result<(), QueryError> {
    let mut found = dependents(cassie, &owned_sequences(cassie, table, Some(column)), &[]);
    found.retain(|dependent| {
        !(name_matches(&dependent.table, table) && same_column(&dependent.column, column))
    });
    if found.is_empty() {
        return Ok(());
    }
    if !cascade {
        let display_name = table.rsplit('.').next().unwrap_or(table);
        let target = format!("{column} of table {display_name}");
        return Err(dependent_error("column", &target, &found));
    }
    drop_defaults(cassie, &found)
}

fn drop_defaults(cassie: &Cassie, dependents: &[DefaultDependent]) -> Result<(), QueryError> {
    for dependent in dependents {
        super::sequence_command::alter_column_drop_default(
            cassie,
            &dependent.table,
            &dependent.column,
        )?;
    }
    Ok(())
}

/// The tables and columns that have `sequence` as their `SERIAL` sequence. An
/// identity sequence stays with its column (`0A000`).
pub(super) fn serial_columns(
    cassie: &Cassie,
    sequence: &str,
) -> Result<Vec<(String, String)>, QueryError> {
    let mut columns = Vec::new();
    for collection in cassie.catalog.list_collections_canonical() {
        for constraint in cassie.catalog.get_constraints(&collection.name) {
            if !constraint
                .default_sequence
                .as_deref()
                .is_some_and(|used| same_relation(cassie, used, sequence))
            {
                continue;
            }
            if constraint.identity.is_some() {
                return Err(QueryError::Cassie(
                    DiagnosticError::new("0A000", "cannot change ownership of identity sequence")
                        .into(),
                ));
            }
            if constraint.default_sequence_owned.is_owned() {
                columns.push((collection.name.clone(), constraint.field));
            }
        }
    }
    Ok(columns)
}

/// Leaves `columns` with the default they have, without owning its sequence.
pub(super) fn release_serial_ownership(
    cassie: &Cassie,
    columns: &[(String, String)],
) -> Result<(), QueryError> {
    for (table, field) in columns {
        let mut constraints = cassie.catalog.get_constraints(table);
        for constraint in constraints
            .iter_mut()
            .filter(|constraint| constraint.field == *field)
        {
            constraint.default_sequence_owned = DefaultSequenceOwnership::shared();
        }
        cassie
            .midge
            .save_constraints(table, constraints.as_slice())
            .map_err(QueryError::from)?;
        cassie.catalog.register_constraints(table, constraints);
    }
    Ok(())
}

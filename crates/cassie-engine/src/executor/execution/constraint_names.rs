//! The name of a constraint that `ALTER TABLE ... ADD` leaves unnamed, and
//! `RENAME CONSTRAINT`.

use cassie_ddl::constraint_lifecycle as ddl;
use cassie_runtime::{CassieError, DiagnosticError};

use super::schema_constraint_helpers::taken_constraint_name;
use super::{scalar_index_rename, Cassie, QueryError};
use crate::catalog::{derive_scoped_name, generated_object_name, local_name, FieldConstraint};

/// Names the constraint of `additions`, unless it is a primary key or has a
/// name, as PostgreSQL does: `<table>_<columns>_<kind>`, with a number when the
/// schema has that name.
pub(super) fn name_added_constraint(
    cassie: &Cassie,
    table: &str,
    additions: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    let Some((kind, _)) = additions.first_mut().and_then(unnamed_rule) else {
        return Ok(());
    };
    let covered = additions
        .iter()
        .flat_map(|addition| &addition.constraint_index_include_fields);
    let columns = additions
        .iter()
        .map(|addition| &addition.field)
        .chain(covered)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("_");
    let relation = local_name(table);
    let mut label = kind.to_owned();
    let mut number = 0_usize;
    let name = loop {
        let name = generated_object_name(&relation, &columns, &label);
        if !has_name(cassie, table, &name, kind == "key")? {
            break name;
        }
        number += 1;
        label = format!("{kind}{number}");
    };
    for addition in additions {
        if let Some((_, unnamed)) = unnamed_rule(addition) {
            *unnamed = Some(name.clone());
        }
    }
    Ok(())
}

/// The kind and the name of the rule that `addition` declares without a name.
fn unnamed_rule(addition: &mut FieldConstraint) -> Option<(&'static str, &mut Option<String>)> {
    let (kind, name) = if addition.unique {
        ("key", &mut addition.unique_name)
    } else if addition.check.is_some() {
        ("check", &mut addition.check_name)
    } else if addition.references_table.is_some() {
        ("fkey", &mut addition.foreign_key_name)
    } else {
        return None;
    };
    name.is_none().then_some((kind, name))
}

/// Whether the schema of `table` has a constraint called `name` or, for a
/// constraint with an index, a relation.
fn has_name(cassie: &Cassie, table: &str, name: &str, has_index: bool) -> Result<bool, QueryError> {
    let canonical = |relation: &str| cassie.midge.canonical_collection_name(relation);
    let table = canonical(table);
    if has_index {
        let database = crate::catalog::relation_database_name(&table)
            .unwrap_or_else(|| cassie.default_database.clone());
        let index = scalar_index_rename::name_beside(&table, name.to_owned());
        if cassie
            .catalog
            .index_relation_name_occupied(&index, &database, true, None)
            .map_err(QueryError::from)?
        {
            return Ok(true);
        }
    }
    let schema = |relation: &str| derive_scoped_name(&canonical(relation), |_| "_".to_owned());
    let own = schema(&table);
    Ok(cassie
        .catalog
        .list_collections_canonical()
        .into_iter()
        .filter(|collection| schema(&collection.name) == own)
        .any(|collection| {
            cassie
                .catalog
                .get_constraints(&collection.name)
                .iter()
                .any(|constraint| constraint.holds_name(&collection.name, name))
        }))
}

/// Renames the constraint `from` of `table` together with its index.
pub(super) fn rename_constraint(
    cassie: &Cassie,
    table: &str,
    from: &str,
    to: &str,
) -> Result<(), QueryError> {
    let gated = [cassie.midge.canonical_collection_name(table)];
    cassie.midge.with_collection_write_gates(&gated, || {
        let mut constraints = cassie.catalog.get_constraints(table);
        let index = ddl::constraint_index_name(table, &constraints, from)
            .and_then(|name| cassie.catalog.get_index(table, &name));
        if index.is_some() {
            let relation = scalar_index_rename::name_beside(table, to.to_owned());
            scalar_index_rename::require_free_name(cassie, &relation).map_err(QueryError::from)?;
        }
        let hides_index =
            index.is_some() && ddl::constraint_index_name(table, &constraints, to).is_some();
        ddl::rename_constraint(table, &mut constraints, from, to)
            .map_err(|error| refusal(table, (from, to), hides_index, error))?;
        let Some(index) = index else {
            cassie
                .midge
                .save_constraints(table, &constraints)
                .map_err(QueryError::from)?;
            cassie.catalog.register_constraints(table, constraints);
            return Ok(());
        };
        for constraint in &mut constraints {
            let names = [&constraint.primary_key_name, &constraint.unique_name];
            if constraint.constraint_index_name.is_some()
                && names.into_iter().flatten().any(|name| name == to)
            {
                constraint.constraint_index_name = Some(to.to_owned());
            }
        }
        scalar_index_rename::store(cassie, table, &index.name, to, constraints)
            .map_err(QueryError::from)
    })
}

fn refusal(
    table: &str,
    (from, to): (&str, &str),
    hides_index: bool,
    error: ddl::ConstraintRenameError,
) -> QueryError {
    let relation = local_name(table);
    let error: CassieError = match error {
        ddl::ConstraintRenameError::Taken if hides_index => {
            DiagnosticError::new("42P07", format!("relation \"{to}\" already exists")).into()
        }
        ddl::ConstraintRenameError::Taken => taken_constraint_name(table, to, "42710"),
        ddl::ConstraintRenameError::Missing => DiagnosticError::new(
            "42704",
            format!("constraint \"{from}\" for table \"{relation}\" does not exist"),
        )
        .into(),
    };
    error.into()
}

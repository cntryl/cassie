//! The name of a constraint that `ALTER TABLE ... ADD` leaves unnamed, and
//! `RENAME CONSTRAINT`.

use cassie_ddl::constraint_lifecycle as ddl;
use cassie_runtime::{CassieError, DiagnosticError};

use super::schema_constraint_helpers::taken_constraint_name;
use super::{scalar_index_rename, Cassie, QueryError};
use crate::catalog::{
    canonical_identifier_component, derive_scoped_name, generated_object_name, local_name,
    FieldConstraint,
};

/// Names the constraint of `additions`, unless it has a name, as PostgreSQL
/// does: `<table>_<columns>_<kind>`, or `<table>_pkey`, with a number when the
/// schema has that name.
pub(super) fn name_added_constraint(
    cassie: &Cassie,
    table: &str,
    additions: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    if additions
        .iter()
        .all(|entry| entry.primary_key && entry.primary_key_name.is_none())
    {
        return name_primary_key(cassie, table, additions);
    }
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
        .map(|column| column_name(column))
        .collect::<Vec<_>>()
        .join("_");
    // The name of a CHECK over several columns has none of them.
    let over_columns = additions
        .iter()
        .filter_map(|addition| addition.check.as_ref())
        .any(|check| check.columns().len() > 1);
    let columns = if over_columns { String::new() } else { columns };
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

/// Merges each UNIQUE that repeats the primary key of a new table or column into
/// the key, as PostgreSQL does: one over the columns of the key in its order,
/// without INCLUDE columns or `NULLS NOT DISTINCT`. A key without a name takes
/// that of the UNIQUE. One that a later `ALTER TABLE` adds is not merged.
pub(in crate::executor::execution) fn merge_repeated_primary_key(
    table: &str,
    constraints: &mut Vec<FieldConstraint>,
) {
    let mut key = constraints
        .iter()
        .filter(|entry| entry.primary_key)
        .map(|entry| (entry.primary_key_ordinal, entry.field.clone()))
        .collect::<Vec<_>>();
    key.sort_by_key(|(ordinal, _)| *ordinal);
    if key.is_empty() {
        return;
    }
    let rules = constraints.as_slice();
    let mut repeated = rules
        .iter()
        .map(|entry| entry.unique && repeats_key(entry, rules, &key))
        .collect::<Vec<_>>()
        .into_iter();

    // The parser names a key of several columns, so its usual names count as none.
    let relation = local_name(table);
    let columns = key.iter().map(|(_, column)| column_name(column));
    let usual_unique = format!("{relation}_{}_key", columns.collect::<Vec<_>>().join("_"));
    let usual_key = format!("{relation}_pkey");
    let several = key.len() > 1;
    let mut declared = None;
    constraints.retain_mut(|entry| {
        if !repeated.next().unwrap_or(false) {
            return true;
        }
        if declared.is_none() {
            let name = entry.unique_name.take();
            declared = name.filter(|name| !several || *name != usual_unique);
        }
        entry.clear_unique();
        // A record beside that of the key has nothing but the UNIQUE.
        entry.primary_key
    });
    let Some(declared) = declared else {
        return;
    };
    for entry in constraints.iter_mut().filter(|entry| entry.primary_key) {
        let name = &mut entry.primary_key_name;
        if name
            .as_ref()
            .is_none_or(|name| several && *name == usual_key)
        {
            *name = Some(declared.clone());
        }
    }
}

/// Whether the UNIQUE of `entry` has the columns of the primary key `key`.
fn repeats_key(
    entry: &FieldConstraint,
    constraints: &[FieldConstraint],
    key: &[(Option<u32>, String)],
) -> bool {
    let mut members = if entry.unique_name.is_some() {
        constraints
            .iter()
            .filter(|other| other.unique && other.unique_name == entry.unique_name)
            .collect::<Vec<_>>()
    } else {
        vec![entry]
    };
    members.sort_by_key(|member| member.unique_ordinal);
    members.iter().all(|member| {
        member.unique_null_policy == crate::catalog::UniqueNullPolicy::Distinct
            && member.constraint_index_include_fields.is_empty()
    }) && members
        .iter()
        .map(|member| &member.field)
        .eq(key.iter().map(|(_, column)| column))
}

/// Gives the keys that a new `table` leaves unnamed a number after their usual
/// name when another relation of the schema has that name. The parser names a
/// key of several columns, so its usual name counts as none.
pub(in crate::executor::execution) fn name_created_keys(
    cassie: &Cassie,
    table: &str,
    constraints: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    name_primary_key(cassie, table, constraints)?;
    name_composite_unique_keys(cassie, table, constraints)?;
    let unnamed = constraints
        .iter_mut()
        .filter(|entry| entry.unique && entry.unique_name.is_none());
    for entry in unnamed {
        let usual = crate::catalog::generated_constraint_name(table, &entry.field, "UNIQUE");
        let free = free_relation_name(cassie, table, &usual)?;
        if free != usual {
            entry.unique_name = Some(free);
        }
    }
    Ok(())
}

fn name_primary_key(
    cassie: &Cassie,
    table: &str,
    constraints: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    let primary = format!("{}_pkey", local_name(table));
    if constraints.iter().any(|entry| entry.primary_key) {
        let free = free_relation_name(cassie, table, &primary)?;
        for entry in constraints.iter_mut().filter(|entry| entry.primary_key) {
            let composite = entry.primary_key_ordinal.is_some();
            let usual = match &entry.primary_key_name {
                None => true,
                Some(name) => composite && *name == primary,
            };
            if usual && free != primary {
                entry.primary_key_name = Some(free.clone());
            }
        }
    }
    Ok(())
}

fn name_composite_unique_keys(
    cassie: &Cassie,
    table: &str,
    constraints: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    let relation = local_name(table);
    let mut keys = std::collections::BTreeMap::<String, Vec<(u32, String)>>::new();
    for entry in constraints.iter().filter(|entry| entry.unique) {
        if let (Some(name), Some(ordinal)) = (&entry.unique_name, entry.unique_ordinal) {
            let columns = keys.entry(name.clone()).or_default();
            columns.push((ordinal, entry.field.clone()));
        }
    }
    for (name, mut columns) in keys {
        columns.sort_unstable();
        let columns = columns.into_iter().map(|(_, column)| column_name(&column));
        let columns = columns.collect::<Vec<_>>().join("_");
        if name != format!("{relation}_{columns}_key") {
            continue;
        }
        let free = free_relation_name(cassie, table, &name)?;
        let named = constraints
            .iter_mut()
            .filter(|entry| entry.unique && entry.unique_name.as_ref() == Some(&name));
        for entry in named {
            entry.unique_name = Some(free.clone());
        }
    }
    Ok(())
}

fn column_name(stored: &str) -> String {
    crate::sql::ColumnIdentifierPath::from_field_name(stored)
        .final_name()
        .to_owned()
}

/// `usual`, or it with the first number that makes it a new relation name beside
/// `table`.
fn free_relation_name(cassie: &Cassie, table: &str, usual: &str) -> Result<String, QueryError> {
    let table = cassie.midge.canonical_collection_name(table);
    let database = crate::catalog::relation_database_name(&table)
        .unwrap_or_else(|| cassie.default_database.clone());
    let mut name = usual.to_owned();
    let mut number = 0_usize;
    loop {
        let relation = scalar_index_rename::name_beside(&table, name.clone());
        let taken = cassie
            .catalog
            .index_relation_name_occupied(&relation, &database, true, None)
            .map_err(QueryError::from)?;
        if !taken {
            return Ok(name);
        }
        number += 1;
        name = format!("{usual}{number}");
    }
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
        let next = canonical_identifier_component(to);
        for constraint in &mut constraints {
            let names = [&constraint.primary_key_name, &constraint.unique_name];
            if constraint.constraint_index_name.is_some()
                && names.into_iter().flatten().any(|name| name == to)
            {
                constraint.constraint_index_name = Some(next.clone());
            }
        }
        scalar_index_rename::store(cassie, table, &index.name, &next, constraints)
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

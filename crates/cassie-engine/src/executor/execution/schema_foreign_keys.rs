//! Connects DDL foreign-key policy to catalog reads and native publication.

use cassie_ddl::constraint_lifecycle::{self as ddl, ConstraintRelation};

use super::{Cassie, QueryError};
use crate::catalog::FieldConstraint;

/// Refuses to drop a key constraint while a FOREIGN KEY references one of its fields.
pub(super) fn reject_referenced_constraint_drop(
    cassie: &Cassie,
    table: &str,
    name: &str,
    fields: &[String],
) -> Result<(), QueryError> {
    let relations = relation_constraint_sets(cassie, None);
    if let Some(dependency) = ddl::referenced_constraint_dependency(table, fields, relations) {
        return Err(still_referenced(format!(
            "cannot drop constraint '{name}' because foreign key on '{}' depends on it",
            dependency.collection
        )));
    }
    Ok(())
}

/// Refuses to drop a key over several columns while a FOREIGN KEY needs it.
pub(super) fn reject_referenced_composite_drop(
    cassie: &Cassie,
    table: &str,
    name: &str,
    plan: &ddl::ConstraintDropPlan<crate::sql::SubqueryOutcome>,
) -> Result<(), QueryError> {
    let fields = plan.constrained_unique_fields.as_slice();
    if fields.len() < 2
        || cassie
            .catalog
            .has_unique_key_over(table, fields, plan.dropped_index.as_deref())
    {
        return Ok(());
    }
    let relations = relation_constraint_sets(cassie, None);
    if let Some(dependency) = ddl::referenced_composite_dependency(table, fields, relations) {
        return Err(still_referenced(format!(
            "cannot drop constraint '{name}' because foreign key on '{}' depends on it",
            dependency.collection
        )));
    }
    Ok(())
}

/// `VALIDATE CONSTRAINT`: checks the rows that a `NOT VALID` foreign key skipped.
/// A constraint that covers every row already stays as it is.
pub(super) fn validate_constraint(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    table: &str,
    name: &str,
) -> Result<(), QueryError> {
    let held = cassie.catalog.get_constraints(table);
    let mut gated = vec![table.to_owned()];
    gated.extend(
        held.iter()
            .filter(|constraint| constraint.foreign_key_constraint_name(table) == name)
            .filter_map(|constraint| constraint.references_table.clone()),
    );
    cassie.midge.with_collection_write_gates(&gated, || {
        let mut constraints = cassie.catalog.get_constraints(table);
        let local = crate::catalog::local_name(table);
        let Some(named) = constraints
            .iter_mut()
            .find(|constraint| constraint.holds_name(table, name))
        else {
            return Err(QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "42704",
                    format!("constraint \"{name}\" of relation \"{local}\" does not exist"),
                )
                .into(),
            ));
        };
        if named.references_table.is_none() || named.foreign_key_constraint_name(table) != name {
            let is_key = [&named.primary_key_name, &named.unique_name]
                .into_iter()
                .flatten()
                .any(|key| key == name);
            if !is_key {
                return Ok(());
            }
            return Err(QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "42809",
                    format!("cannot validate constraint \"{name}\" of relation \"{local}\""),
                )
                .with_detail(
                    "This operation is not supported for this type of constraint.".to_owned(),
                )
                .into(),
            ));
        }
        if !named.foreign_key_not_valid() {
            return Ok(());
        }
        named.mark_foreign_key_valid();
        let key = named.clone();
        cassie.validate_existing_foreign_key_rows(session, table, &[key])?;
        save_constraints(cassie, table, constraints)
    })
}

fn still_referenced(message: String) -> QueryError {
    QueryError::Cassie(cassie_runtime::DiagnosticError::new("2BP01", message).into())
}

/// Refuses to drop a table while a FOREIGN KEY on another table references it.
pub(super) fn reject_referenced_table_drop(cassie: &Cassie, table: &str) -> Result<(), QueryError> {
    let relations = relation_constraint_sets(cassie, Some(table));
    let Some(dependency) = ddl::referenced_table_dependency(table, relations) else {
        return Ok(());
    };
    Err(still_referenced(format!(
        "cannot drop table '{table}' because foreign key '{}' on '{}' depends on it",
        dependency.constraint_name, dependency.collection
    )))
}

/// Removes FOREIGN KEY constraints that depend on a table dropped with CASCADE.
pub(crate) fn drop_referencing_foreign_keys_on_table(
    cassie: &Cassie,
    table: &str,
) -> Result<(), QueryError> {
    drop_referencing_foreign_keys(cassie, table, None)
}

/// Removes FOREIGN KEY constraints that depend on a column dropped with CASCADE.
pub(super) fn drop_referencing_foreign_keys_on_column(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    for (key, _) in lost_keys(cassie, table, field) {
        drop_referencing_foreign_keys(cassie, table, Some(&key))?;
    }
    drop_referencing_foreign_keys(cassie, table, Some(field))
}

fn drop_referencing_foreign_keys(
    cassie: &Cassie,
    table: &str,
    field: Option<&str>,
) -> Result<(), QueryError> {
    let relations = relation_constraint_sets(cassie, None);
    for (dependent_table, constraint_name) in
        ddl::foreign_keys_to_drop_for_target(table, field, relations)
    {
        super::schema_constraint_helpers::alter_table_drop_constraint(
            cassie,
            &dependent_table,
            &constraint_name,
            false,
        )?;
    }
    Ok(())
}

/// Refuses to drop a unique index that is the only key referenced by a FOREIGN KEY.
pub(super) fn reject_referenced_unique_index_drop(
    cassie: &Cassie,
    table: &str,
    index: &crate::catalog::IndexMeta,
) -> Result<(), QueryError> {
    if !index.unique {
        return Ok(());
    }
    let fields = index.normalized_fields();
    let has_alternative_unique_key = match fields.as_slice() {
        [field] => cassie
            .catalog
            .has_unique_key_on(table, field, Some(&index.name)),
        [] => false,
        fields => cassie
            .catalog
            .has_unique_key_over(table, fields, Some(&index.name)),
    };
    let relations = relation_constraint_sets(cassie, None);
    let Some(dependency) = ddl::referenced_unique_index_dependency(
        table,
        &fields,
        has_alternative_unique_key,
        relations,
    ) else {
        return Ok(());
    };
    Err(still_referenced(format!(
        "cannot drop index '{}' because foreign key constraint '{}' on '{}' depends on it",
        index.name, dependency.constraint_name, dependency.collection
    )))
}

/// Refuses to drop a column while a FOREIGN KEY declared on another column references it
/// or a key whose index covers it.
pub(super) fn reject_referenced_column_drop(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    let relations = relation_constraint_sets(cassie, None);
    if let Some(dependency) = ddl::referenced_column_dependency(table, field, relations) {
        return Err(dependent_foreign_key(
            table,
            field,
            &dependency,
            &format!("column {field} of table {table}"),
        ));
    }
    for (key, index) in lost_keys(cassie, table, field) {
        // A foreign key on the dropped column goes with it.
        let relations = relation_constraint_sets(cassie, None).map(|mut relation| {
            if relation.collection.eq_ignore_ascii_case(table) {
                relation.constraints.retain(|constraint| {
                    !crate::sql::ColumnIdentifierPath::same_stored_field(&constraint.field, field)
                        && !constraint.foreign_key_uses(field)
                });
            }
            relation
        });
        if let Some(dependency) = ddl::referenced_constraint_dependency(table, &[key], relations) {
            let index = format!("index {index}");
            return Err(dependent_foreign_key(table, field, &dependency, &index));
        }
    }
    Ok(())
}

fn dependent_foreign_key(
    table: &str,
    field: &str,
    dependency: &ddl::ForeignKeyDependency,
    needed: &str,
) -> QueryError {
    QueryError::Cassie(
        cassie_runtime::DiagnosticError::new(
            "2BP01",
            format!(
                "cannot drop column {field} of table {table} because other objects depend on it"
            ),
        )
        .with_detail(format!(
            "constraint {} on table {} depends on {needed}",
            dependency.constraint_name, dependency.collection
        ))
        .with_hint("Use DROP ... CASCADE to drop the dependent objects too.")
        .into(),
    )
}

/// The keys that `table` loses with a column that their index covers (#2328).
fn lost_keys(cassie: &Cassie, table: &str, field: &str) -> Vec<(String, String)> {
    ddl::unique_keys_lost_with_covered_column(
        field,
        &cassie.catalog.get_constraints(table),
        &cassie.catalog.list_indexes(table),
    )
}

/// Removes every rule of a dropped column and publishes the table's new
/// metadata.
pub(super) fn drop_column_rules(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    let mut constraints = cassie.catalog.get_constraints(table);
    if !ddl::drop_column_constraints(field, &mut constraints) {
        return Ok(());
    }
    save_constraints(cassie, table, constraints)
}

/// Points every FOREIGN KEY that references `table.from` at `table.to`.
pub(super) fn rename_referenced_field(
    cassie: &Cassie,
    table: &str,
    from: &str,
    to: &str,
) -> Result<(), QueryError> {
    rewrite_references(cassie, |constraints| {
        ddl::rewrite_referenced_field(constraints, table, from, to)
    })
}

/// Points every FOREIGN KEY that references `table` at `next_table`.
pub(super) fn rename_referenced_table(
    cassie: &Cassie,
    table: &str,
    next_table: &str,
) -> Result<(), QueryError> {
    rewrite_references(cassie, |constraints| {
        ddl::rewrite_referenced_table(constraints, table, next_table)
    })
}

fn rewrite_references(
    cassie: &Cassie,
    mut rewrite: impl FnMut(&mut [FieldConstraint]) -> bool,
) -> Result<(), QueryError> {
    for collection in cassie.catalog.list_collections_canonical() {
        let mut constraints = cassie.catalog.get_constraints(&collection.name);
        if rewrite(&mut constraints) {
            save_constraints(cassie, &collection.name, constraints)?;
        }
    }
    Ok(())
}

/// Fetch one relation at a time. Alternate keys and composite indexes can
/// rule out a dependency before even listing catalog relations.
fn relation_constraint_sets<'a>(
    cassie: &'a Cassie,
    skip_table: Option<&'a str>,
) -> impl Iterator<Item = ConstraintRelation<crate::sql::SubqueryOutcome>> + 'a {
    std::iter::once_with(move || cassie.catalog.list_collections_canonical())
        .flatten()
        .filter(move |collection| {
            !skip_table.is_some_and(|name| collection.name.eq_ignore_ascii_case(name))
        })
        .map(move |collection| ConstraintRelation {
            constraints: cassie.catalog.get_constraints(&collection.name),
            collection: collection.name,
        })
}

fn save_constraints(
    cassie: &Cassie,
    table: &str,
    constraints: Vec<FieldConstraint>,
) -> Result<(), QueryError> {
    cassie
        .midge
        .save_constraints(table, &constraints)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_constraints(table, constraints);
    Ok(())
}

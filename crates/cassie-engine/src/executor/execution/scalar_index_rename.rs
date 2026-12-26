//! Scalar index metadata rename without rewriting stored index entries.
use super::schema_constraint_helpers::taken_constraint_name;
use super::{empty_command, Cassie, QueryError};
use crate::catalog::{local_name, FieldConstraint, IndexKind, IndexMeta};
use crate::sql::ast::AlterIndexStatement;
use cassie_ddl::constraint_lifecycle as ddl;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use cassie_runtime::QueryResult;

pub(super) fn rename(
    cassie: &Cassie,
    statement: &AlterIndexStatement,
    new_name: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("ALTER INDEX", controls)?;
    if statement.collection.is_empty() && statement.if_exists {
        return Ok(output);
    }
    let logical = cassie
        .catalog
        .materialized_projection_for_output(&statement.collection)
        .map(|projection| projection.collection);
    let execute = || rename_gated(cassie, statement, new_name, controls);
    if let Some(logical) = logical {
        cassie.midge.with_collection_gates(&[logical], execute)?;
    } else {
        execute()?;
    }
    Ok(output)
}

fn rename_gated(
    cassie: &Cassie,
    statement: &AlterIndexStatement,
    new_name: &str,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    let collection = cassie
        .catalog
        .materialized_projection_for_output(&statement.collection)
        .and_then(|projection| projection.active_output_collection().map(str::to_owned))
        .unwrap_or_else(|| statement.collection.clone());
    let canonical = cassie.midge.canonical_collection_name(&collection);
    cassie.midge.with_collection_gates(&[canonical], || {
        controls.check_interruption()?;
        let Some(index) = cassie.midge.get_index(&collection, &statement.name)? else {
            if statement.if_exists {
                return Ok(());
            }
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Index,
                name: statement.name.clone(),
            });
        };
        if index.kind != IndexKind::Scalar {
            return Err(CassieError::Unsupported(
                "ALTER INDEX RENAME supports scalar indexes only".into(),
            ));
        }
        require_free_name(cassie, new_name)?;
        let mut constraints = cassie.catalog.get_constraints(&collection);
        follow_index(&mut constraints, &index, &collection, new_name)?;
        controls.check_interruption()?;
        cassie
            .midge
            .release_staged_index_name(&collection, new_name)?;
        store(cassie, &collection, &index.name, new_name, constraints)
    })
}

/// Refuses the scoped name `new_name` when a relation or an index has it (`42P07`).
pub(super) fn require_free_name(cassie: &Cassie, new_name: &str) -> Result<(), CassieError> {
    if cassie.catalog.relation_exists(new_name)
        || cassie.catalog.all_indexes_snapshot().iter().any(|other| {
            let Some(owner) = active_owner(cassie, other) else {
                return false;
            };
            let scoped = scoped_index_name(&owner, &other.name);
            cassie.midge.canonical_collection_name(&scoped)
                == cassie.midge.canonical_collection_name(new_name)
        })
    {
        return Err(CassieError::CatalogObjectAlreadyExists {
            kind: CatalogObjectKind::Index,
            name: new_name.to_string(),
        });
    }
    Ok(())
}

/// Renames the index `current` of `collection`, whose write gate is held, and
/// stores the `constraints`, which use the new name already.
pub(super) fn store(
    cassie: &Cassie,
    collection: &str,
    current: &str,
    new_name: &str,
    constraints: Vec<FieldConstraint>,
) -> Result<(), CassieError> {
    let mut updated = cassie
        .midge
        .rename_index_and_constraints_with_held_collection_gate(
            collection,
            current,
            new_name,
            &constraints,
        )?;
    cassie.catalog.unregister_index(collection, current);
    collection.clone_into(&mut updated.collection);
    cassie.catalog.register_index(updated);
    cassie.catalog.register_constraints(collection, constraints);
    Ok(())
}

fn active_owner(cassie: &Cassie, index: &IndexMeta) -> Option<String> {
    let Some(projection) = cassie
        .catalog
        .materialized_projection_for_output(&index.collection)
    else {
        return Some(index.collection.clone());
    };
    if cassie
        .catalog
        .is_sql_materialized_view(&projection.collection)
        && projection.active_output_collection() != Some(index.collection.as_str())
    {
        return None;
    }
    Some(projection.collection)
}

/// Gives the constraint that `index` backs, if there is one, its new name too.
fn follow_index(
    constraints: &mut [FieldConstraint],
    index: &IndexMeta,
    collection: &str,
    new_name: &str,
) -> Result<(), CassieError> {
    let next = local_name(new_name);
    let backs_constraint =
        ddl::rename_constraint_of_index(collection, constraints, &local_name(&index.name), &next)
            .map_err(|_| taken_constraint_name(collection, &next, "42710"))?;
    if backs_constraint {
        for constraint in constraints {
            let names = [&constraint.primary_key_name, &constraint.unique_name];
            if names.into_iter().flatten().any(|name| *name == next) {
                constraint.constraint_index_name = Some(new_name.to_string());
            }
        }
    }
    Ok(())
}

fn scoped_index_name(owner: &str, name: &str) -> String {
    name_beside(owner, local_name(name))
}

/// The name of an index `local` of the table `owner`, with the table's schema.
pub(super) fn name_beside(owner: &str, local: String) -> String {
    let path =
        crate::sql::ast::IdentifierPath::parse(owner).expect("catalog owner is a valid name");
    let mut parts = path.values().map(str::to_owned).collect::<Vec<_>>();
    *parts.last_mut().expect("owner has a local component") = local;
    crate::sql::ast::IdentifierPath::from_values(parts).into_string()
}

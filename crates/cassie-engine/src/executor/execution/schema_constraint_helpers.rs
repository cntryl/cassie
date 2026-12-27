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
    let duplicate_key_name = additions.iter().enumerate().any(|(index, addition)| {
        let names = [
            addition
                .primary_key
                .then_some(addition.primary_key_name.as_deref())
                .flatten(),
            addition
                .unique
                .then_some(addition.unique_name.as_deref())
                .flatten(),
        ];
        names.into_iter().flatten().any(|name| {
            existing
                .iter()
                .chain(additions[..index].iter())
                .any(|held| {
                    [
                        held.primary_key
                            .then_some(held.primary_key_name.as_deref())
                            .flatten(),
                        held.unique.then_some(held.unique_name.as_deref()).flatten(),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|candidate| candidate.eq_ignore_ascii_case(name))
                })
        })
    });
    crate::catalog::name_new_constraints(table, existing, additions).map_err(|name| {
        let code = if duplicate_key_name { "42P07" } else { "42710" };
        taken_constraint_name(table, &name, code).into()
    })
}

pub(super) fn taken_constraint_name(
    table: &str,
    name: &str,
    code: &'static str,
) -> cassie_runtime::CassieError {
    let relation = crate::catalog::local_name(table);
    cassie_runtime::DiagnosticError::new(
        code,
        format!("constraint \"{name}\" for relation \"{relation}\" already exists"),
    )
    .into()
}

pub(in crate::executor::execution) fn assign_constraint_identities(
    cassie: &Cassie,
    table: &str,
    existing: &[FieldConstraint],
    constraints: &mut [FieldConstraint],
) -> Result<(), QueryError> {
    use std::collections::BTreeMap;

    let mut allocated = BTreeMap::<(u8, String), u32>::new();
    let mut oid = |kind: u8, name: String| -> Result<u32, QueryError> {
        if let Some(oid) = allocated.get(&(kind, name.clone())) {
            return Ok(*oid);
        }
        let identity = cassie
            .midge
            .allocate_object_id()
            .map_err(QueryError::from)?;
        let oid = crate::catalog::object_identity::normal_oid(identity).ok_or_else(|| {
            QueryError::General("constraint catalog OID space exhausted".to_owned())
        })?;
        allocated.insert((kind, name), oid);
        Ok(oid)
    };
    let composite_primary_key = constraints.iter().filter(|entry| entry.primary_key).count() > 1;
    for constraint in constraints {
        if constraint.primary_key {
            let name = constraint
                .primary_key_name
                .clone()
                .unwrap_or_else(|| format!("{}_pkey", crate::catalog::local_name(table)));
            constraint.primary_key_name = Some(name.clone());
            if constraint.primary_key_oid.is_none() {
                constraint.primary_key_oid = Some(oid(0, name)?);
            }
        }
        // Earlier versions stored a UNIQUE that repeats a one-column primary key
        // without a name. The key stands for it.
        if constraint.unique
            && (!constraint.primary_key
                || composite_primary_key
                || constraint.unique_name.is_some())
        {
            let name = constraint.unique_name.clone().unwrap_or_else(|| {
                crate::catalog::generated_constraint_name(table, &constraint.field, "UNIQUE")
            });
            constraint.unique_name = Some(name.clone());
            if constraint.unique_oid.is_none() {
                constraint.unique_oid = Some(oid(1, name)?);
            }
        }
        if constraint.check.is_some() {
            let name = constraint.check_constraint_name(table);
            constraint.check_name = Some(name.clone());
            if constraint.check_oid.is_none() {
                constraint.check_oid = Some(oid(2, name)?);
            }
        }
        if constraint.references_table.is_some() {
            let name = constraint.foreign_key_constraint_name(table);
            constraint.foreign_key_name = Some(name.clone());
            if constraint.foreign_key_oid.is_none() {
                constraint.foreign_key_oid = Some(oid(3, name)?);
            }
        }
        if constraint.not_null {
            if constraint.not_null_oid.is_none() {
                let prior = existing.iter().find(|held| {
                    crate::sql::ColumnIdentifierPath::same_stored_field(
                        &held.field,
                        &constraint.field,
                    ) && held.not_null
                });
                if let Some(prior) = prior {
                    constraint.not_null_name.clone_from(&prior.not_null_name);
                    constraint.not_null_oid = prior.not_null_oid;
                }
            }
            let name = constraint.not_null_name.clone().unwrap_or_else(|| {
                crate::catalog::generated_constraint_name(table, &constraint.field, "NOT NULL")
            });
            constraint.not_null_name = Some(name.clone());
            if constraint.not_null_oid.is_none() {
                constraint.not_null_oid = Some(oid(4, name)?);
            }
        }
    }
    Ok(())
}

pub(in crate::executor::execution) fn reject_constraint_relation_name_collisions(
    cassie: &Cassie,
    table: &str,
    existing: &[FieldConstraint],
    additions: &[FieldConstraint],
    dropped_indexes: &std::collections::BTreeSet<String>,
) -> Result<(), QueryError> {
    reject_duplicate_constraint_kinds(table, existing, additions)?;
    let backing_names = additions
        .iter()
        .flat_map(|constraint| {
            [
                constraint
                    .primary_key
                    .then_some(constraint.primary_key_name.as_deref())
                    .flatten(),
                constraint
                    .unique
                    .then_some(constraint.unique_name.as_deref())
                    .flatten(),
            ]
            .into_iter()
            .flatten()
        })
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    for name in backing_names {
        let scoped = cassie_core::catalog::scope::derive_scoped_name(table, |_| name.clone());
        let attached = additions.iter().any(|constraint| {
            constraint.unique
                && constraint
                    .unique_name
                    .as_deref()
                    .is_some_and(|held| held.eq_ignore_ascii_case(&name))
                && constraint
                    .constraint_index_name
                    .as_deref()
                    .is_some_and(|held| crate::catalog::name_matches(held, &scoped))
        });
        let relation_collision = cassie.catalog.relation_exists(&scoped)
            || cassie.catalog.sequence_exists(&scoped)
            || cassie.catalog.all_indexes_snapshot().iter().any(|index| {
                let candidate =
                    cassie_core::catalog::scope::derive_scoped_name(&index.collection, |_| {
                        crate::catalog::local_name(&index.name).clone()
                    });
                let own = crate::catalog::name_matches(&index.collection, table);
                candidate.eq_ignore_ascii_case(&scoped)
                    && !(own
                        && dropped_indexes
                            .iter()
                            .any(|dropped| crate::catalog::name_matches(&index.name, dropped)))
                    && !(attached
                        && crate::catalog::name_matches(&index.collection, table)
                        && crate::catalog::local_name(&index.name) == name)
            });
        if relation_collision {
            return Err(QueryError::Cassie(cassie_runtime::CassieError::from(
                cassie_runtime::DiagnosticError::new(
                    "42P07",
                    format!("relation \"{name}\" already exists"),
                ),
            )));
        }
    }
    Ok(())
}

fn reject_duplicate_constraint_kinds(
    table: &str,
    existing: &[FieldConstraint],
    additions: &[FieldConstraint],
) -> Result<(), QueryError> {
    let mut names = std::collections::BTreeMap::<String, u8>::new();
    for constraint in existing.iter().chain(additions) {
        for (kind, name) in [
            constraint.primary_key.then(|| {
                (
                    0,
                    constraint.primary_key_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(
                            table,
                            &constraint.field,
                            "PRIMARY KEY",
                        )
                    }),
                )
            }),
            constraint.unique.then(|| {
                (
                    1,
                    constraint.unique_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(
                            table,
                            &constraint.field,
                            "UNIQUE",
                        )
                    }),
                )
            }),
            constraint.check.is_some().then(|| {
                (
                    2,
                    constraint.check_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(table, &constraint.field, "CHECK")
                    }),
                )
            }),
            constraint.references_table.is_some().then(|| {
                (
                    3,
                    constraint.foreign_key_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(
                            table,
                            &constraint.field,
                            "FOREIGN KEY",
                        )
                    }),
                )
            }),
            constraint.not_null.then(|| {
                (
                    4,
                    constraint.not_null_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(
                            table,
                            &constraint.field,
                            "NOT NULL",
                        )
                    }),
                )
            }),
        ]
        .into_iter()
        .flatten()
        {
            if names
                .insert(name.clone(), kind)
                .is_some_and(|previous| previous != kind)
            {
                return Err(QueryError::Cassie(cassie_runtime::CassieError::from(
                    cassie_runtime::DiagnosticError::new(
                        "42710",
                        format!("constraint \"{name}\" already exists"),
                    ),
                )));
            }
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
    let mut constraints = cassie.catalog.get_constraints(table);
    if let Some(field) = ddl::not_null_constraint_column(table, &constraints, name) {
        return crate::executor::execution::column_storage_command::drop_not_null(
            cassie, table, field,
        );
    }
    assign_constraint_identities(cassie, table, &[], &mut constraints)?;
    let had_primary_key = has_primary_key(&constraints);
    let plan =
        ddl::plan_constraint_drop(table, constraints, name, if_exists).map_err(|message| {
            QueryError::Cassie(cassie_runtime::CassieError::from(
                cassie_runtime::DiagnosticError::new("42704", message),
            ))
        })?;
    let Some(plan) = plan else {
        return Ok(());
    };
    super::schema_foreign_keys::reject_referenced_composite_drop(cassie, table, name, &plan)?;
    // A foreign key depends on the primary key of a column that also has a
    // UNIQUE constraint, so only the latter can go.
    let mut depended = plan.constrained_unique_fields.clone();
    if !had_primary_key || has_primary_key(&plan.remaining_constraints) {
        depended = ddl::unique_fields_without_constraints(&plan.remaining_constraints, depended);
    }
    super::schema_foreign_keys::reject_referenced_constraint_drop(cassie, table, name, &depended)?;
    for index in save_without_constraint(cassie, table, plan)? {
        drop_constraint_index(cassie, table, &index)?;
    }
    Ok(())
}

fn has_primary_key(constraints: &[FieldConstraint]) -> bool {
    constraints.iter().any(|constraint| constraint.primary_key)
}

/// Drops the UNIQUE constraints whose index covers `field`, which is about to
/// be dropped. Dropping the column removes the indexes.
pub(super) fn drop_constraints_covering(
    cassie: &Cassie,
    table: &str,
    field: &str,
) -> Result<(), QueryError> {
    let covering = ddl::unique_constraints_covering(
        table,
        field,
        &cassie.catalog.get_constraints(table),
        &cassie.catalog.list_indexes(table),
    );
    for name in covering {
        let constraints = cassie.catalog.get_constraints(table);
        let plan = ddl::plan_constraint_drop(table, constraints, &name, true)
            .map_err(QueryError::General)?;
        if let Some(plan) = plan {
            save_without_constraint(cassie, table, plan)?;
        }
    }
    Ok(())
}

/// Saves the rules that a constraint drop leaves and releases the reservations
/// of its values. Returns the indexes that no constraint needs any more.
fn save_without_constraint(
    cassie: &Cassie,
    table: &str,
    mut plan: ddl::ConstraintDropPlan<crate::sql::SubqueryOutcome>,
) -> Result<Vec<String>, QueryError> {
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
    Ok(removed_indexes)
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
        // An earlier step of the transaction can have dropped a constraint of this
        // name.
        cassie
            .midge
            .release_staged_index_name(table, &index.name)
            .map_err(QueryError::from)?;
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

/// Refuses to drop an index that backs a UNIQUE or PRIMARY KEY constraint.
pub(super) fn reject_constraint_index_drop(
    cassie: &Cassie,
    table: &str,
    index: &str,
) -> Result<(), QueryError> {
    if let Some(message) =
        ddl::constraint_index_drop_error(table, &cassie.catalog.get_constraints(table), index)
    {
        return Err(QueryError::Cassie(cassie_runtime::CassieError::from(
            cassie_runtime::DiagnosticError::new("2BP01", message),
        )));
    }
    Ok(())
}

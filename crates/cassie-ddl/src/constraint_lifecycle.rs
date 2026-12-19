//! Constraint lifecycle policy over explicit SQL and catalog declarations.

use cassie_core::catalog::declarations::UniqueNullPolicy;
use cassie_sql::catalog_declarations::IndexMeta;
use cassie_sql::column_identifier::ColumnIdentifierPath;
use cassie_sql::composite_unique::{
    composite_primary_key_constraints, composite_unique_constraints,
};
use cassie_sql::declarations::{generated_constraint_name, FieldConstraint};

/// One catalog relation's stored constraint set, borrowed for policy checks.
pub struct ConstraintRelation<'a, A = ()> {
    /// Canonical collection name returned by the catalog.
    pub collection: &'a str,
    /// Constraints currently registered for `collection`.
    pub constraints: &'a [FieldConstraint<A>],
}

/// The foreign-key location and target field that make a DDL operation unsafe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyDependency {
    /// Collection that declares the foreign key.
    pub collection: String,
    /// Stored or generated name of the foreign key.
    pub constraint_name: String,
    /// Referenced field spelling stored in the foreign key.
    pub referenced_field: Option<String>,
}

/// The data-only effects of dropping one named constraint.
#[derive(Debug)]
pub struct ConstraintDropPlan<A> {
    /// Constraint set after the named rule has been removed.
    pub remaining_constraints: Vec<FieldConstraint<A>>,
    /// Fields whose PRIMARY KEY or UNIQUE rule was removed.
    pub constrained_unique_fields: Vec<String>,
    /// Index names whose constraint ownership is released.
    pub removed_indexes: Vec<String>,
    /// Fields whose unique-key reservations can be released.
    pub released_unique_fields: Vec<String>,
}

/// Assigns PostgreSQL's table-level generated name to an unnamed composite key.
pub fn assign_composite_primary_key_name<A>(table: &str, additions: &mut [FieldConstraint<A>]) {
    let primary_key_members = additions
        .iter()
        .filter(|constraint| constraint.primary_key)
        .count();
    if primary_key_members > 1
        && additions
            .iter()
            .filter(|constraint| constraint.primary_key)
            .all(|constraint| constraint.primary_key_name.is_none())
    {
        let name = format!("{}_pkey", cassie_core::catalog::scope::local_name(table));
        for constraint in additions {
            if constraint.primary_key {
                constraint.primary_key_name = Some(name.clone());
            }
        }
    }
}

/// Validates and annotates a `UNIQUE USING INDEX` attachment from supplied metadata.
pub fn validate_constraint_index_attachment<A>(
    table: &str,
    existing: &[FieldConstraint<A>],
    additions: &mut [FieldConstraint<A>],
    attached_index: Option<&IndexMeta>,
) -> Result<Option<String>, String> {
    let attached_index_name = additions
        .iter()
        .find_map(|constraint| constraint.constraint_index_name.clone());
    let Some(index_name) = attached_index_name.as_ref() else {
        return Ok(attached_index_name);
    };
    let attached_index = attached_index
        .ok_or_else(|| format!("index '{index_name}' disappeared before constraint attachment"))?;
    if existing.iter().any(|constraint| {
        (constraint.unique || constraint.primary_key)
            && constraint
                .unique_constraint_name(table)
                .eq_ignore_ascii_case(&attached_index.name)
    }) {
        return Err(format!(
            "index '{}' already backs a table constraint",
            attached_index.name
        ));
    }
    if !attached_index.can_back_unique_constraint() {
        return Err(format!(
            "index '{}' cannot back a UNIQUE constraint",
            attached_index.name
        ));
    }
    for constraint in additions {
        if constraint.unique {
            constraint.constraint_index_name = Some(index_name.clone());
        }
    }
    Ok(attached_index_name)
}

/// Derives state cleanup for a named constraint without performing publication.
pub fn plan_constraint_drop<A>(
    table: &str,
    mut constraints: Vec<FieldConstraint<A>>,
    name: &str,
    if_exists: bool,
) -> Result<Option<ConstraintDropPlan<A>>, String> {
    let dropped_index = constraint_index_to_drop(table, &constraints, name);
    let mut constrained_unique_fields = Vec::new();
    let mut found = false;
    for constraint in &mut constraints {
        if constraint_name_matches(
            table,
            &constraint.field,
            "PRIMARY KEY",
            constraint.primary_key_name.as_ref(),
            name,
        ) {
            constrained_unique_fields.push(constraint.field.clone());
            constraint.primary_key = false;
            constraint.primary_key_name = None;
            constraint.primary_key_ordinal = None;
            if !constraint.not_null_ownership.is_explicit() {
                constraint.not_null = false;
            }
            constraint.not_null_ownership = constraint.not_null_ownership.without_primary_key();
            found = true;
        }
        if constraint_name_matches(
            table,
            &constraint.field,
            "UNIQUE",
            constraint.unique_name.as_ref(),
            name,
        ) {
            constrained_unique_fields.push(constraint.field.clone());
            constraint.unique = false;
            constraint.unique_null_policy = UniqueNullPolicy::Distinct;
            constraint.unique_name = None;
            constraint.unique_ordinal = None;
            found = true;
        }
        if constraint_name_matches(
            table,
            &constraint.field,
            "CHECK",
            constraint.check_name.as_ref(),
            name,
        ) {
            constraint.check = None;
            constraint.check_name = None;
            found = true;
        }
        if constraint_name_matches(
            table,
            &constraint.field,
            "FOREIGN KEY",
            constraint.foreign_key_name.as_ref(),
            name,
        ) {
            constraint.clear_foreign_key();
            found = true;
        }
    }
    if !found {
        if if_exists {
            return Ok(None);
        }
        return Err(format!(
            "constraint '{name}' does not exist on collection '{table}'"
        ));
    }

    constraints.retain(constraint_is_populated);
    let removed_indexes = released_constraint_indexes(table, &constraints, dropped_index);
    let released_unique_fields =
        unique_fields_without_constraints(&constraints, constrained_unique_fields.clone());
    Ok(Some(ConstraintDropPlan {
        remaining_constraints: constraints,
        constrained_unique_fields,
        removed_indexes,
        released_unique_fields,
    }))
}

/// Composite constraint names that include `field`, in primary-key then unique order.
#[must_use]
pub fn composite_constraints_on_field<A>(
    field: &str,
    constraints: &[FieldConstraint<A>],
) -> Vec<String> {
    composite_primary_key_constraints(constraints)
        .into_iter()
        .chain(composite_unique_constraints(constraints))
        .filter(|composite| {
            composite
                .fields
                .iter()
                .any(|member| ColumnIdentifierPath::same_stored_field(member, field))
        })
        .map(|composite| composite.name)
        .collect()
}

/// Returns an error when `index` is required by a table key constraint.
#[must_use]
pub fn constraint_index_drop_error<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    index: &str,
) -> Option<String> {
    let required_by_primary_key = constraints.iter().any(|constraint| {
        constraint.primary_key
            && primary_key_index_name(table, constraint).eq_ignore_ascii_case(index)
    });
    let required_by_unique_constraint = constraints.iter().any(|constraint| {
        constraint.unique
            && !constraint.primary_key
            && constraint
                .unique_constraint_name(table)
                .eq_ignore_ascii_case(index)
    });
    if required_by_primary_key || required_by_unique_constraint {
        Some(format!(
            "cannot drop index '{index}' because constraint '{index}' on '{table}' requires it; drop the constraint instead"
        ))
    } else {
        None
    }
}

/// Finds an inbound foreign key that depends on a key constraint being dropped.
#[must_use]
pub fn referenced_constraint_dependency<A>(
    table: &str,
    fields: &[String],
    relations: &[ConstraintRelation<'_, A>],
) -> Option<ForeignKeyDependency> {
    relations.iter().find_map(|relation| {
        relation.constraints.iter().find_map(|constraint| {
            if references_table(constraint, table)
                && fields
                    .iter()
                    .any(|field| references_field(constraint, field))
            {
                Some(foreign_key_dependency(relation.collection, constraint))
            } else {
                None
            }
        })
    })
}

/// Finds an inbound foreign key that blocks dropping `table` without CASCADE.
#[must_use]
pub fn referenced_table_dependency<A>(
    table: &str,
    relations: &[ConstraintRelation<'_, A>],
) -> Option<ForeignKeyDependency> {
    relations.iter().find_map(|relation| {
        if relation.collection.eq_ignore_ascii_case(table) {
            return None;
        }
        relation
            .constraints
            .iter()
            .find(|constraint| references_table(constraint, table))
            .map(|constraint| foreign_key_dependency(relation.collection, constraint))
    })
}

/// Finds an inbound foreign key that blocks dropping `table.field` without CASCADE.
#[must_use]
pub fn referenced_column_dependency<A>(
    table: &str,
    field: &str,
    relations: &[ConstraintRelation<'_, A>],
) -> Option<ForeignKeyDependency> {
    relations.iter().find_map(|relation| {
        relation.constraints.iter().find_map(|constraint| {
            let declared_on_dropped_column = relation.collection.eq_ignore_ascii_case(table)
                && ColumnIdentifierPath::same_stored_field(&constraint.field, field);
            if references_table(constraint, table)
                && references_field(constraint, field)
                && !declared_on_dropped_column
            {
                Some(foreign_key_dependency(relation.collection, constraint))
            } else {
                None
            }
        })
    })
}

/// Finds an inbound foreign key that depends solely on a dropped unique index.
#[must_use]
pub fn referenced_unique_index_dependency<A>(
    table: &str,
    index: &IndexMeta,
    has_alternative_unique_key: bool,
    relations: &[ConstraintRelation<'_, A>],
) -> Option<ForeignKeyDependency> {
    if !index.unique || has_alternative_unique_key {
        return None;
    }
    let fields = index.normalized_fields();
    let [field] = fields.as_slice() else {
        return None;
    };
    relations.iter().find_map(|relation| {
        relation.constraints.iter().find_map(|constraint| {
            if references_table(constraint, table) && references_field(constraint, field) {
                Some(foreign_key_dependency(relation.collection, constraint))
            } else {
                None
            }
        })
    })
}

/// Foreign keys to remove for a CASCADE drop of a relation or referenced field.
#[must_use]
pub fn foreign_keys_to_drop_for_target<A>(
    table: &str,
    field: Option<&str>,
    relations: &[ConstraintRelation<'_, A>],
) -> Vec<(String, String)> {
    let mut dependents = Vec::new();
    for relation in relations {
        for constraint in relation.constraints {
            if references_table(constraint, table)
                && field.is_none_or(|field| references_field(constraint, field))
                && !(relation.collection.eq_ignore_ascii_case(table)
                    && field.is_some_and(|field| {
                        ColumnIdentifierPath::same_stored_field(&constraint.field, field)
                    }))
            {
                dependents.push((
                    relation.collection.to_string(),
                    constraint.foreign_key_constraint_name(relation.collection),
                ));
            }
        }
    }
    dependents
}

/// Removes a foreign key declared on `field` while preserving other column metadata.
pub fn clear_foreign_keys_on_column<A>(
    field: &str,
    constraints: &mut Vec<FieldConstraint<A>>,
) -> bool {
    let mut changed = false;
    for constraint in constraints.iter_mut() {
        if ColumnIdentifierPath::same_stored_field(&constraint.field, field)
            && constraint.references_table.is_some()
        {
            constraint.clear_foreign_key();
            changed = true;
        }
    }
    if changed {
        constraints.retain(constraint_is_populated);
    }
    changed
}

/// Rewrites references to `table.from` within one relation's constraint set.
pub fn rewrite_referenced_field<A>(
    constraints: &mut [FieldConstraint<A>],
    table: &str,
    from: &str,
    to: &str,
) -> bool {
    let mut changed = false;
    for constraint in constraints {
        if references_table(constraint, table) && references_field(constraint, from) {
            constraint.references_field = Some(to.to_string());
            changed = true;
        }
    }
    changed
}

/// Rewrites references to `table` within one relation's constraint set.
pub fn rewrite_referenced_table<A>(
    constraints: &mut [FieldConstraint<A>],
    table: &str,
    next_table: &str,
) -> bool {
    let mut changed = false;
    for constraint in constraints {
        if references_table(constraint, table) {
            constraint.references_table = Some(next_table.to_string());
            changed = true;
        }
    }
    changed
}

fn foreign_key_dependency<A>(
    collection: &str,
    constraint: &FieldConstraint<A>,
) -> ForeignKeyDependency {
    ForeignKeyDependency {
        collection: collection.to_string(),
        constraint_name: constraint.foreign_key_constraint_name(collection),
        referenced_field: constraint.references_field.clone(),
    }
}

fn references_table<A>(constraint: &FieldConstraint<A>, table: &str) -> bool {
    constraint
        .references_table
        .as_deref()
        .is_some_and(|target| target.eq_ignore_ascii_case(table))
}

fn references_field<A>(constraint: &FieldConstraint<A>, field: &str) -> bool {
    constraint
        .references_field
        .as_deref()
        .is_some_and(|target| ColumnIdentifierPath::same_stored_field(target, field))
}

fn constraint_name_matches<A>(
    table: &str,
    field: &str,
    kind: &str,
    explicit_name: Option<&String>,
    requested_name: &str,
) -> bool {
    explicit_name.is_some_and(|name| name.eq_ignore_ascii_case(requested_name))
        || (explicit_name.is_none()
            && generated_constraint_name(table, field, kind).eq_ignore_ascii_case(requested_name))
}

fn constraint_is_populated<A>(constraint: &FieldConstraint<A>) -> bool {
    constraint.primary_key
        || constraint.unique
        || constraint.not_null
        || constraint.default_value.is_some()
        || constraint.default_expression.is_some()
        || constraint.default_sequence.is_some()
        || constraint.check.is_some()
        || constraint.references_table.is_some()
        || constraint.storage.is_some()
        || constraint.compression.is_some()
}

fn unique_fields_without_constraints<A>(
    constraints: &[FieldConstraint<A>],
    candidates: Vec<String>,
) -> Vec<String> {
    candidates
        .into_iter()
        .filter(|field| {
            !constraints.iter().any(|constraint| {
                ColumnIdentifierPath::same_stored_field(&constraint.field, field)
                    && (constraint.unique || constraint.primary_key)
            })
        })
        .collect()
}

fn released_constraint_indexes<A>(
    table: &str,
    remaining: &[FieldConstraint<A>],
    dropped_index: Option<String>,
) -> Vec<String> {
    let mut indexes = dropped_index.into_iter().collect::<Vec<_>>();
    if !remaining.iter().any(|constraint| constraint.primary_key) {
        indexes.push(format!(
            "{}_pkey",
            cassie_core::catalog::scope::local_name(table)
        ));
    }
    indexes
}

fn constraint_index_to_drop<A>(
    table: &str,
    constraints: &[FieldConstraint<A>],
    name: &str,
) -> Option<String> {
    let composite_primary_key = composite_primary_key_constraints(constraints)
        .into_iter()
        .find(|constraint| constraint.name.eq_ignore_ascii_case(name))
        .map(|constraint| constraint.name);
    let primary_key = constraints
        .iter()
        .find(|constraint| {
            constraint.primary_key
                && constraint_name_matches(
                    table,
                    &constraint.field,
                    "PRIMARY KEY",
                    constraint.primary_key_name.as_ref(),
                    name,
                )
        })
        .map(|constraint| primary_key_index_name(table, constraint));
    let composite_unique = composite_unique_constraints(constraints)
        .into_iter()
        .find(|constraint| constraint.name.eq_ignore_ascii_case(name))
        .map(|constraint| constraint.name);
    composite_primary_key
        .or(primary_key)
        .or(composite_unique)
        .or_else(|| {
            constraints
                .iter()
                .find(|constraint| {
                    constraint.unique
                        && !constraint.primary_key
                        && constraint_name_matches(
                            table,
                            &constraint.field,
                            "UNIQUE",
                            constraint.unique_name.as_ref(),
                            name,
                        )
                })
                .map(|constraint| constraint.unique_constraint_name(table))
        })
}

fn primary_key_index_name<A>(table: &str, constraint: &FieldConstraint<A>) -> String {
    constraint
        .primary_key_name
        .clone()
        .unwrap_or_else(|| format!("{}_pkey", cassie_core::catalog::scope::local_name(table)))
}

#[cfg(test)]
mod tests {
    use cassie_sql::catalog_declarations::{IndexKind, IndexMeta};
    use cassie_sql::declarations::{FieldConstraint, NotNullOwnership};

    use super::*;

    fn unique_constraint(field: &str, name: &str) -> FieldConstraint {
        let mut constraint = FieldConstraint::new(field);
        constraint.unique = true;
        constraint.unique_name = Some(name.to_string());
        constraint.constraint_index_name = Some(name.to_string());
        constraint
    }

    fn foreign_key(
        field: &str,
        name: &str,
        referenced_table: &str,
        referenced_field: &str,
    ) -> FieldConstraint {
        let mut constraint = FieldConstraint::new(field);
        constraint.references_table = Some(referenced_table.to_string());
        constraint.references_field = Some(referenced_field.to_string());
        constraint.foreign_key_name = Some(name.to_string());
        constraint
    }

    fn index(name: &str, field: &str, unique: bool) -> IndexMeta {
        IndexMeta {
            definition_semantics_version: 0,
            collection: "orders".to_string(),
            name: name.to_string(),
            field: field.to_string(),
            fields: vec![field.to_string()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique,
            options: Default::default(),
        }
    }

    #[test]
    fn should_name_only_unnamed_composite_primary_key_members() {
        // Arrange
        let mut additions = vec![
            {
                let mut constraint = FieldConstraint::new("tenant_id");
                constraint.primary_key = true;
                constraint.primary_key_ordinal = Some(0);
                constraint
            },
            {
                let mut constraint = FieldConstraint::new("order_id");
                constraint.primary_key = true;
                constraint.primary_key_ordinal = Some(1);
                constraint
            },
        ];

        // Act
        assign_composite_primary_key_name("orders", &mut additions);

        // Assert
        assert!(additions
            .iter()
            .all(|constraint| constraint.primary_key_name.as_deref() == Some("orders_pkey")));
        assert_eq!(additions[0].primary_key_ordinal, Some(0));
        assert_eq!(additions[1].primary_key_ordinal, Some(1));
    }

    #[test]
    fn should_preserve_explicit_not_null_when_primary_key_is_dropped() {
        // Arrange
        let mut primary_key = FieldConstraint::new("id");
        primary_key.primary_key = true;
        primary_key.primary_key_name = Some("orders_pk".to_string());
        primary_key.not_null = true;
        primary_key.not_null_ownership = NotNullOwnership::ExplicitAndPrimaryKey;

        // Act
        let plan = plan_constraint_drop("orders", vec![primary_key], "orders_pk", false)
            .expect("valid drop")
            .expect("constraint is present");

        // Assert
        assert_eq!(plan.remaining_constraints.len(), 1);
        assert!(!plan.remaining_constraints[0].primary_key);
        assert!(plan.remaining_constraints[0].not_null);
        assert_eq!(
            plan.remaining_constraints[0].not_null_ownership,
            NotNullOwnership::Explicit
        );
        assert_eq!(plan.constrained_unique_fields, vec!["id"]);
        assert_eq!(plan.released_unique_fields, vec!["id"]);
    }

    #[test]
    fn should_plan_unique_constraint_cleanup_without_releasing_primary_key() {
        // Arrange
        let mut primary_key = FieldConstraint::new("id");
        primary_key.primary_key = true;
        primary_key.primary_key_name = Some("orders_pk".to_string());
        let unique = unique_constraint("email", "orders_email_key");

        // Act
        let plan = plan_constraint_drop(
            "orders",
            vec![primary_key, unique],
            "orders_email_key",
            false,
        )
        .expect("valid drop")
        .expect("constraint is present");

        // Assert
        assert_eq!(plan.constrained_unique_fields, vec!["email"]);
        assert_eq!(plan.released_unique_fields, vec!["email"]);
        assert_eq!(plan.removed_indexes, vec!["orders_email_key"]);
        assert_eq!(plan.remaining_constraints.len(), 1);
        assert!(plan.remaining_constraints[0].primary_key);
    }

    #[test]
    fn should_ignore_missing_constraint_only_when_if_exists_is_set() {
        // Arrange
        let existing = vec![FieldConstraint::new("id")];

        // Act
        let ignored = plan_constraint_drop("orders", existing.clone(), "absent", true);
        let rejected = plan_constraint_drop("orders", existing, "absent", false);

        // Assert
        assert!(ignored.expect("IF EXISTS is valid").is_none());
        assert!(rejected
            .expect_err("a required constraint must exist")
            .contains("does not exist"));
    }

    #[test]
    fn should_reject_constraint_index_attachment_that_cannot_back_unique_constraint() {
        // Arrange
        let existing = Vec::new();
        let mut additions = vec![unique_constraint("email", "orders_email_key")];
        let partial_index = IndexMeta {
            predicate: Some("email IS NOT NULL".to_string()),
            ..index("orders_email_key", "email", true)
        };

        // Act
        let result = validate_constraint_index_attachment(
            "orders",
            &existing,
            &mut additions,
            Some(&partial_index),
        );

        // Assert
        assert!(result
            .expect_err("partial indexes cannot back UNIQUE constraints")
            .contains("cannot back a UNIQUE constraint"));
    }

    #[test]
    fn should_attach_supported_unique_index_using_its_supplied_catalog_name() {
        // Arrange
        let existing = Vec::new();
        let mut additions = vec![unique_constraint("email", "orders_email_key")];
        let attached_index = index("email_source", "email", true);
        additions[0].constraint_index_name = Some("email_source".to_string());

        // Act
        let attached = validate_constraint_index_attachment(
            "orders",
            &existing,
            &mut additions,
            Some(&attached_index),
        )
        .expect("compatible index can back the constraint");

        // Assert
        assert_eq!(attached.as_deref(), Some("email_source"));
        assert_eq!(
            additions[0].constraint_index_name.as_deref(),
            Some("email_source")
        );
    }

    #[test]
    fn should_release_only_the_dropped_column_composite_constraints() {
        // Arrange
        let constraints = vec![
            {
                let mut constraint = FieldConstraint::new("tenant_id");
                constraint.primary_key = true;
                constraint.primary_key_name = Some("orders_pkey".to_string());
                constraint.primary_key_ordinal = Some(0);
                constraint
            },
            {
                let mut constraint = FieldConstraint::new("order_id");
                constraint.primary_key = true;
                constraint.primary_key_name = Some("orders_pkey".to_string());
                constraint.primary_key_ordinal = Some(1);
                constraint
            },
            {
                let mut constraint = FieldConstraint::new("email");
                constraint.unique = true;
                constraint.unique_name = Some("orders_email_key".to_string());
                constraint.unique_ordinal = Some(0);
                constraint
            },
            {
                let mut constraint = FieldConstraint::new("region");
                constraint.unique = true;
                constraint.unique_name = Some("orders_email_key".to_string());
                constraint.unique_ordinal = Some(1);
                constraint
            },
        ];

        // Act
        let names = composite_constraints_on_field("order_id", &constraints);

        // Assert
        assert_eq!(names, vec!["orders_pkey"]);
    }

    #[test]
    fn should_select_only_referencing_foreign_keys_for_cascade_drop() {
        // Arrange
        let tree_constraints = vec![
            foreign_key("id", "tree_self_fk", "tree", "id"),
            foreign_key("parent_id", "tree_parent_fk", "tree", "id"),
        ];
        let child_constraints = vec![foreign_key("tree_id", "child_tree_fk", "tree", "id")];
        let relations = [
            ConstraintRelation {
                collection: "tree",
                constraints: &tree_constraints,
            },
            ConstraintRelation {
                collection: "child",
                constraints: &child_constraints,
            },
        ];

        // Act
        let dropped = foreign_keys_to_drop_for_target("tree", Some("id"), &relations);

        // Assert
        assert_eq!(
            dropped,
            vec![
                ("tree".to_string(), "tree_parent_fk".to_string()),
                ("child".to_string(), "child_tree_fk".to_string()),
            ]
        );
    }

    #[test]
    fn should_find_foreign_key_that_depends_on_a_named_key_constraint() {
        // Arrange
        let parent_constraints = vec![unique_constraint("email", "parent_email_key")];
        let child_constraints = vec![foreign_key(
            "parent_email",
            "child_parent_fk",
            "parents",
            "email",
        )];
        let relations = [
            ConstraintRelation {
                collection: "parents",
                constraints: &parent_constraints,
            },
            ConstraintRelation {
                collection: "children",
                constraints: &child_constraints,
            },
        ];

        // Act
        let dependency =
            referenced_constraint_dependency("parents", &["email".to_string()], &relations);

        // Assert
        let dependency = dependency.expect("foreign key depends on the key field");
        assert_eq!(dependency.collection, "children");
        assert_eq!(dependency.constraint_name, "child_parent_fk");
    }

    #[test]
    fn should_ignore_self_reference_when_finding_a_blocked_table_drop() {
        // Arrange
        let tree_constraints = vec![foreign_key("parent_id", "tree_parent_fk", "tree", "id")];
        let child_constraints = vec![foreign_key("tree_id", "child_tree_fk", "tree", "id")];
        let relations = [
            ConstraintRelation {
                collection: "tree",
                constraints: &tree_constraints,
            },
            ConstraintRelation {
                collection: "child",
                constraints: &child_constraints,
            },
        ];

        // Act
        let dependency = referenced_table_dependency("tree", &relations);

        // Assert
        let dependency = dependency.expect("external reference blocks the drop");
        assert_eq!(dependency.collection, "child");
        assert_eq!(dependency.constraint_name, "child_tree_fk");
    }

    #[test]
    fn should_allow_dropping_a_column_that_only_has_its_own_foreign_key() {
        // Arrange
        let tree_constraints = vec![foreign_key("id", "tree_fk", "tree", "id")];
        let relations = [ConstraintRelation {
            collection: "tree",
            constraints: &tree_constraints,
        }];

        // Act
        let dependency = referenced_column_dependency("tree", "id", &relations);

        // Assert
        assert!(dependency.is_none());
    }

    #[test]
    fn should_keep_a_referenced_unique_index_when_an_alternate_key_exists() {
        // Arrange
        let child_constraints = vec![foreign_key(
            "parent_email",
            "child_parent_fk",
            "parents",
            "email",
        )];
        let relations = [ConstraintRelation {
            collection: "children",
            constraints: &child_constraints,
        }];
        let unique_index = index("email_source", "email", true);

        // Act
        let without_alternative =
            referenced_unique_index_dependency("parents", &unique_index, false, &relations);
        let with_alternative =
            referenced_unique_index_dependency("parents", &unique_index, true, &relations);

        // Assert
        assert!(without_alternative.is_some());
        assert!(with_alternative.is_none());
    }

    #[test]
    fn should_rewrite_only_foreign_keys_that_reference_the_renamed_column() {
        // Arrange
        let mut constraints = vec![
            foreign_key("parent_id", "parent_fk", "parents", "ID"),
            foreign_key("other_id", "other_fk", "other", "id"),
        ];

        // Act
        let changed = rewrite_referenced_field(&mut constraints, "parents", "id", "next_id");

        // Assert
        assert!(changed);
        assert_eq!(constraints[0].references_field.as_deref(), Some("next_id"));
        assert_eq!(constraints[1].references_field.as_deref(), Some("id"));
    }

    #[test]
    fn should_rewrite_foreign_key_relation_when_referenced_table_is_renamed() {
        // Arrange
        let mut constraints = vec![
            foreign_key("parent_id", "parent_fk", "parents", "id"),
            foreign_key("other_id", "other_fk", "other", "id"),
        ];

        // Act
        let changed = rewrite_referenced_table(&mut constraints, "parents", "archived_parents");

        // Assert
        assert!(changed);
        assert_eq!(
            constraints[0].references_table.as_deref(),
            Some("archived_parents")
        );
        assert_eq!(constraints[1].references_table.as_deref(), Some("other"));
    }

    #[test]
    fn should_keep_non_foreign_key_metadata_when_local_foreign_key_is_removed() {
        // Arrange
        let mut local_foreign_key = foreign_key("parent_id", "parent_fk", "parents", "id");
        local_foreign_key.default_value = Some(serde_json::json!(7));
        let unrelated_foreign_key = foreign_key("owner_id", "owner_fk", "owners", "id");
        let mut constraints = vec![local_foreign_key, unrelated_foreign_key];

        // Act
        let changed = clear_foreign_keys_on_column("parent_id", &mut constraints);

        // Assert
        assert!(changed);
        assert_eq!(constraints.len(), 1);
        assert_eq!(constraints[0].field, "parent_id");
        assert_eq!(constraints[0].default_value, Some(serde_json::json!(7)));
        assert_eq!(constraints[0].references_table, None);
    }

    #[test]
    fn should_allow_dropping_an_index_that_does_not_back_a_constraint() {
        // Arrange
        let constraints = vec![unique_constraint("email", "orders_email_key")];
        let index_name = "email_lookup";

        // Act
        let error = constraint_index_drop_error("orders", &constraints, index_name);

        // Assert
        assert!(error.is_none());
    }

    #[test]
    fn should_reject_dropping_the_index_that_backs_a_key_constraint() {
        // Arrange
        let constraints = vec![unique_constraint("email", "orders_email_key")];

        // Act
        let error = constraint_index_drop_error("orders", &constraints, "orders_email_key");

        // Assert
        assert!(error
            .expect("the unique index backs the constraint")
            .contains("drop the constraint instead"));
    }
}

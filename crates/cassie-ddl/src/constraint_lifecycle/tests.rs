use super::*;
use cassie_sql::catalog_declarations::{IndexKind, IndexMeta};
use cassie_sql::declarations::{ConstraintCheck, ConstraintOperator, NotNullOwnership};

type FieldConstraint = cassie_sql::declarations::FieldConstraint<()>;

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
        options: std::collections::BTreeMap::new(),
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
    let mut plan = plan_constraint_drop("orders", vec![primary_key], "orders_pk", false)
        .expect("valid drop")
        .expect("constraint is present");

    let removed_indexes = prune_constraint_metadata(
        "orders",
        &mut plan.remaining_constraints,
        plan.dropped_index,
    );
    let released_fields = unique_fields_without_constraints(
        &plan.remaining_constraints,
        plan.constrained_unique_fields.clone(),
    );

    // Assert
    assert_eq!(removed_indexes, ["orders_pk", "orders_pkey"]);
    assert_eq!(plan.remaining_constraints.len(), 1);
    assert!(!plan.remaining_constraints[0].primary_key);
    assert!(plan.remaining_constraints[0].not_null);
    assert_eq!(
        plan.remaining_constraints[0].not_null_ownership,
        NotNullOwnership::Explicit
    );
    assert_eq!(plan.constrained_unique_fields, vec!["id"]);
    assert_eq!(released_fields, vec!["id"]);
}

#[test]
fn should_plan_unique_constraint_cleanup_without_releasing_primary_key() {
    // Arrange
    let mut primary_key = FieldConstraint::new("id");
    primary_key.primary_key = true;
    primary_key.primary_key_name = Some("orders_pk".to_string());
    let unique = unique_constraint("email", "orders_email_key");

    // Act
    let mut plan = plan_constraint_drop(
        "orders",
        vec![primary_key, unique],
        "orders_email_key",
        false,
    )
    .expect("valid drop")
    .expect("constraint is present");

    let removed_indexes = prune_constraint_metadata(
        "orders",
        &mut plan.remaining_constraints,
        plan.dropped_index,
    );
    let released_fields = unique_fields_without_constraints(
        &plan.remaining_constraints,
        plan.constrained_unique_fields.clone(),
    );

    // Assert
    assert_eq!(plan.constrained_unique_fields, vec!["email"]);
    assert_eq!(released_fields, vec!["email"]);
    assert_eq!(removed_indexes, vec!["orders_email_key"]);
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
            collection: "tree".to_owned(),
            constraints: tree_constraints,
        },
        ConstraintRelation {
            collection: "child".to_owned(),
            constraints: child_constraints,
        },
    ];

    // Act
    let dropped = foreign_keys_to_drop_for_target("tree", Some("id"), relations);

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
            collection: "parents".to_owned(),
            constraints: parent_constraints,
        },
        ConstraintRelation {
            collection: "children".to_owned(),
            constraints: child_constraints,
        },
    ];

    // Act
    let dependency = referenced_constraint_dependency("parents", &["email".to_string()], relations);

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
            collection: "tree".to_owned(),
            constraints: tree_constraints,
        },
        ConstraintRelation {
            collection: "child".to_owned(),
            constraints: child_constraints,
        },
    ];

    // Act
    let dependency = referenced_table_dependency(
        "tree",
        relations.into_iter().chain(std::iter::once_with(|| {
            panic!("read past the first inbound foreign key")
        })),
    );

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
        collection: "tree".to_owned(),
        constraints: tree_constraints,
    }];

    // Act
    let dependency = referenced_column_dependency("tree", "id", relations);

    // Assert
    assert!(dependency.is_none());
}

#[test]
fn should_allow_dropping_a_referenced_unique_index_when_an_alternate_key_exists() {
    // Arrange
    let child_constraints = vec![foreign_key(
        "parent_email",
        "child_parent_fk",
        "parents",
        "email",
    )];
    let relations = [ConstraintRelation {
        collection: "children".to_owned(),
        constraints: child_constraints,
    }];
    let unique_index = index("email_source", "email", true);

    // Act
    let fields = unique_index.normalized_fields();
    let without_alternative =
        referenced_unique_index_dependency("parents", &fields, false, relations);
    let with_alternative = referenced_unique_index_dependency(
        "parents",
        &fields,
        true,
        std::iter::once_with(|| -> ConstraintRelation<()> {
            panic!("unnecessary foreign key scan with an alternate key")
        }),
    );

    // Assert
    assert!(without_alternative.is_some());
    assert!(with_alternative.is_none());
}

#[test]
fn should_rewrite_only_foreign_keys_that_reference_the_renamed_column() {
    // Arrange
    let mut constraints = vec![
        foreign_key("parent_id", "parent_fk", "parents", "id"),
        foreign_key("quoted_id", "quoted_fk", "parents", "ID"),
        foreign_key("other_id", "other_fk", "other", "id"),
    ];

    // Act
    let changed = rewrite_referenced_field(&mut constraints, "parents", "id", "next_id");

    // Assert
    assert!(changed);
    assert_eq!(constraints[0].references_field.as_deref(), Some("next_id"));
    assert_eq!(constraints[1].references_field.as_deref(), Some("ID"));
    assert_eq!(constraints[2].references_field.as_deref(), Some("id"));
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
    assert_eq!(constraints.len(), 2);
    assert_eq!(
        constraints[1],
        foreign_key("owner_id", "owner_fk", "owners", "id")
    );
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

#[test]
fn should_leave_composite_key_untouched_when_last_member_is_named() {
    // Arrange
    let mut additions = ["tenant", "note", "id"].map(FieldConstraint::new);
    additions[0].primary_key = true;
    additions[2].primary_key = true;
    additions[2].primary_key_name = Some("explicit".into());
    // Act
    assign_composite_primary_key_name("orders", &mut additions);
    // Assert
    assert!(additions[0].primary_key_name.is_none());
    assert!(additions[1].primary_key_name.is_none());
    assert_eq!(additions[2].primary_key_name.as_deref(), Some("explicit"));
}

#[test]
fn should_match_only_the_canonical_generated_name_for_a_quoted_table() {
    // Arrange
    let table = r#"store.public."Café.Orders""#;
    let mut unique = FieldConstraint::new("café_id_");
    unique.unique = true;
    let matching_name = "CAFé.ORDERS_CAFé_ID__KEY";
    let wrong_names = [
        "store.public.café.orders_café_id__key",
        "CAFÉ.ORDERS_CAFé_ID__KEY",
        "CAFé.ORDERS_CAFÉ_ID__KEY",
        "café.orders_café_id_key",
        "café.orders-café_id__key",
        "key",
    ];

    // Act
    let plan = plan_constraint_drop(table, vec![unique.clone()], matching_name, false)
        .expect("valid drop")
        .expect("matching constraint exists");
    let misses =
        wrong_names.map(|name| plan_constraint_drop(table, vec![unique.clone()], name, true));

    // Assert
    assert_eq!(
        plan.dropped_index.as_deref(),
        Some("Café.Orders_café_id__key")
    );
    assert_eq!(plan.constrained_unique_fields, ["café_id_"]);
    unique.unique = false;
    assert_eq!(plan.remaining_constraints, [unique]);
    for (name, miss) in wrong_names.into_iter().zip(misses) {
        assert!(miss.expect("IF EXISTS is valid").is_none(), "{name}");
    }
}

#[test]
fn should_drop_only_the_generated_constraint_kind_requested() {
    // Arrange
    let table = "orders";
    let mut constraint = foreign_key("parent_id", "fk", "parents", "id");
    constraint.foreign_key_name = None;
    constraint.primary_key = true;
    constraint.primary_key_ordinal = Some(0);
    constraint.check = Some(ConstraintCheck {
        field: "parent_id".to_owned(),
        field_cast: None,
        value_cast: None,
        operator: ConstraintOperator::Gt,
        value: serde_json::json!(0),
        bound_expression: None,
    });
    let mut without_primary = constraint.clone();
    without_primary.primary_key = false;
    without_primary.primary_key_ordinal = None;
    without_primary.not_null = true;
    without_primary.not_null_ownership = NotNullOwnership::Explicit;
    let mut without_foreign = constraint.clone();
    without_foreign.clear_foreign_key();
    let mut without_check = constraint.clone();
    without_check.check = None;
    let cases = [
        ("ORDERS_PKEY", without_primary, Some("orders_pkey")),
        ("ORDERS_PARENT_ID_FKEY", without_foreign, None),
        ("ORDERS_PARENT_ID_CHECK", without_check, None),
    ];

    // Act
    let plans = cases.each_ref().map(|(name, _, _)| {
        plan_constraint_drop(table, vec![constraint.clone()], name, false)
            .expect("valid drop")
            .expect("matching constraint exists")
    });
    let misses = ["orders_parent_id fkey", "orders_parent_id_fkéy", "KEY"]
        .map(|name| plan_constraint_drop(table, vec![constraint.clone()], name, true));

    // Assert
    for ((name, remaining, index), plan) in cases.into_iter().zip(plans) {
        assert_eq!(plan.remaining_constraints, [remaining], "{name}");
        assert_eq!(plan.dropped_index.as_deref(), index, "{name}");
        let fields = if index.is_some() {
            &["parent_id"][..]
        } else {
            &[]
        };
        assert_eq!(plan.constrained_unique_fields.as_slice(), fields, "{name}");
    }
    for miss in misses {
        assert!(miss.expect("IF EXISTS is valid").is_none());
    }
}

#[test]
fn should_match_inactive_generated_constraints_given_raw_table_fallback() {
    // Arrange
    let table = "raw..Orders";
    let mut constraint = FieldConstraint::new("");
    constraint.not_null = true;
    constraint.not_null_ownership = NotNullOwnership::Explicit;
    constraint.unique_null_policy = UniqueNullPolicy::NotDistinct;

    // Act
    let plan = plan_constraint_drop(table, vec![constraint.clone()], "RAW..ORDERS__KEY", false)
        .expect("valid drop")
        .expect("generated names can match inactive declarations");
    let miss = plan_constraint_drop(table, vec![constraint.clone()], "orders__key", true);

    // Assert
    constraint.unique_null_policy = UniqueNullPolicy::Distinct;
    assert_eq!(plan.remaining_constraints, [constraint]);
    assert_eq!(plan.constrained_unique_fields, [""]);
    assert!(plan.dropped_index.is_none());
    assert!(miss.expect("IF EXISTS is valid").is_none());
}

#[test]
fn should_preserve_primary_index_precedence_given_a_matching_explicit_unique_alias() {
    // Arrange
    let mut primary = FieldConstraint::new("id");
    primary.primary_key = true;
    let unique = unique_constraint("email", "orders_pkey");
    let constraints = vec![primary, unique];

    // Act
    let plan = plan_constraint_drop("orders", constraints.clone(), "orders_pkey", false)
        .expect("valid drop")
        .expect("the generated and explicit names match");
    let miss = plan_constraint_drop("orders", constraints, "orders_email_key", true);

    // Assert
    assert_eq!(plan.dropped_index.as_deref(), Some("orders_pkey"));
    assert_eq!(plan.constrained_unique_fields, ["id", "email"]);
    assert!(!plan.remaining_constraints[0].primary_key);
    assert!(!plan.remaining_constraints[1].unique);
    assert!(miss.expect("IF EXISTS is valid").is_none());
}

fn named_check(field: &str, name: &str) -> FieldConstraint {
    let mut constraint = FieldConstraint::new(field);
    constraint.check = Some(ConstraintCheck {
        field: field.to_owned(),
        field_cast: None,
        value_cast: None,
        operator: ConstraintOperator::Gt,
        value: serde_json::json!(0),
        bound_expression: None,
    });
    constraint.check_name = Some(name.to_owned());
    constraint
}

// Control: passes without the fix as well. Older versions stored an unquoted
// name with its capitals.
#[test]
fn should_drop_a_constraint_whose_only_name_differs_in_case() {
    // Arrange
    let constraints = vec![named_check("a", "Abc"), named_check("b", "other")];

    // Act
    let plan = plan_constraint_drop("orders", constraints, "abc", false)
        .expect("valid drop")
        .expect("one name matches");

    // Assert
    assert!(plan.remaining_constraints[0].check.is_none());
    assert!(plan.remaining_constraints[1].check.is_some());
}

#[test]
fn should_prefer_the_constraint_with_the_requested_spelling() {
    // Arrange
    let constraints = vec![
        named_check("a", "Abc"),
        named_check("b", "abc"),
        foreign_key("c", "ABC", "parents", "id"),
    ];

    // Act
    let plan = plan_constraint_drop("orders", constraints, "abc", false)
        .expect("valid drop")
        .expect("the name exists");

    // Assert
    assert!(plan.remaining_constraints[0].check.is_some());
    assert!(plan.remaining_constraints[1].check.is_none());
    assert!(plan.remaining_constraints[2].references_table.is_some());
}

#[test]
fn should_not_choose_between_two_names_that_differ_in_case() {
    // Arrange
    let constraints = vec![named_check("a", "Abc"), named_check("b", "aBC")];

    // Act
    let refused = plan_constraint_drop("orders", constraints, "abc", false);

    // Assert
    assert_eq!(
        refused.expect_err("two names match"),
        "constraint 'abc' does not exist on collection 'orders'"
    );
}

fn covering(name: &str, key: &str, covered: &str) -> IndexMeta {
    let mut index = index(name, key, true);
    index.include_fields = vec![covered.to_string()];
    index
}

#[test]
fn should_name_the_unique_constraints_whose_index_covers_a_column() {
    // Arrange
    let mut renamed = unique_constraint("b", "ignored");
    renamed.unique_name = None;
    renamed.constraint_index_include_fields = vec!["y".to_string()];
    let constraints = [
        unique_constraint("a", "orders_u"),
        renamed,
        unique_constraint("c", "orders_plain"),
    ];
    let indexes = [
        covering("ORDERS_U", "a", "y"),
        covering("before_the_rename_b_key", "b", "y"),
        index("orders_plain", "c", true),
        // Another index on the key of a constraint does not tie it to `y`.
        covering("orders_i", "c", "y"),
    ];

    // Act
    let names = ["y", "a", "z"]
        .map(|field| unique_constraints_covering("orders", field, &constraints, &indexes));

    // Assert
    assert_eq!(names[0], ["orders_u", "orders_b_key"]);
    assert_eq!(names[1], Vec::<String>::new());
    assert_eq!(names[2], Vec::<String>::new());
}

#[test]
fn should_list_the_keys_that_go_with_a_covered_column() {
    // Arrange
    let mut primary = FieldConstraint::new("d");
    primary.primary_key = true;
    let mut partial = index("orders_partial", "a", true);
    partial.predicate = Some("a > 0".to_string());
    let indexes = [
        covering("orders_a", "a", "y"),
        partial,
        index("orders_plain", "a", false),
        covering("orders_c", "c", "y"),
        index("orders_c_too", "c", true),
        covering("orders_d", "d", "y"),
    ];

    // Act
    let keys = unique_keys_lost_with_covered_column("y", &[primary], &indexes);

    // Assert
    assert_eq!(keys, [("a".to_string(), "orders_a".to_string())]);
}

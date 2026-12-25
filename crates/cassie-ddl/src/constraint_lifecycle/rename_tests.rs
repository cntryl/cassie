use super::{
    constraint_index_name, rename_constraint, rename_constraint_of_index, ConstraintRenameError,
};
use crate::constraint_lifecycle::plan_constraint_drop;
use cassie_sql::declarations::{ConstraintCheck, ConstraintOperator};

type FieldConstraint = cassie_sql::declarations::FieldConstraint<()>;

/// `orders` with an unnamed primary key on `id`, an unnamed UNIQUE and a CHECK
/// on `code`, and a foreign key on `parent`.
fn constraints() -> Vec<FieldConstraint> {
    let mut key = FieldConstraint::new("id");
    key.primary_key = true;
    key.not_null = true;
    let mut code = FieldConstraint::new("code");
    code.unique = true;
    code.not_null = true;
    code.check = Some(ConstraintCheck {
        field: "code".to_owned(),
        field_cast: None,
        value_cast: None,
        operator: ConstraintOperator::Gt,
        value: serde_json::json!(0),
        bound_expression: None,
    });
    code.check_name = Some("positive".to_owned());
    let mut parent = FieldConstraint::new("parent");
    parent.references_table = Some("orders".to_owned());
    parent.foreign_key_name = Some("child".to_owned());
    vec![key, code, parent]
}

#[test]
fn should_rename_the_constraint_that_a_table_lists() {
    // Arrange
    let renames = [
        ("orders_pkey", Some("orders_pkey")),
        ("orders_code_key", Some("orders_code_key")),
        ("positive", None),
        ("child", None),
        ("orders_code_not_null", None),
    ];

    for (from, index) in renames {
        let mut renamed = constraints();

        // Act
        let named_index = constraint_index_name("orders", &renamed, from);
        let outcome = rename_constraint("orders", &mut renamed, from, "next");
        let again = rename_constraint("orders", &mut renamed, from, "other");

        // Assert
        assert_eq!(named_index.as_deref(), index, "{from}");
        assert_eq!(outcome, Ok(()), "{from}");
        assert_eq!(again, Err(ConstraintRenameError::Missing), "{from}");
        let names = renamed
            .iter()
            .flat_map(|constraint| {
                [
                    &constraint.primary_key_name,
                    &constraint.unique_name,
                    &constraint.check_name,
                    &constraint.foreign_key_name,
                    &constraint.not_null_name,
                ]
            })
            .filter(|name| name.as_deref() == Some("next"))
            .count();
        assert_eq!(names, 1, "{from}");
    }
}

#[test]
fn should_say_why_a_constraint_keeps_its_name() {
    // Arrange
    let mut kept = constraints();
    let before = kept.clone();

    // Act
    let outcomes = [
        ("absent", "next"),
        ("positive", "positive"),
        ("positive", "orders_pkey"),
        ("orders_code_key", "positive"),
    ]
    .map(|(from, to)| rename_constraint("orders", &mut kept, from, to));

    // Assert
    assert_eq!(
        outcomes,
        [
            Err(ConstraintRenameError::Missing),
            Err(ConstraintRenameError::Taken),
            Err(ConstraintRenameError::Taken),
            Err(ConstraintRenameError::Taken),
        ]
    );
    assert_eq!(kept, before);
}

#[test]
fn should_rename_only_the_constraint_that_an_index_backs() {
    // Arrange
    let mut renamed = constraints();

    // Act
    let key = rename_constraint_of_index("orders", &mut renamed, "orders_pkey", "orders_pk");
    let plain = rename_constraint_of_index("orders", &mut renamed, "positive", "next");
    let taken = rename_constraint_of_index("orders", &mut renamed, "orders_code_key", "child");

    // Assert
    assert_eq!(key, Ok(true));
    assert_eq!(plain, Ok(false));
    assert_eq!(taken, Err(ConstraintRenameError::Taken));
    assert_eq!(renamed[0].primary_key_name.as_deref(), Some("orders_pk"));
    assert_eq!(renamed[1].check_name.as_deref(), Some("positive"));
    assert_eq!(renamed[1].unique_name, None);
}

#[test]
fn should_drop_only_the_primary_key_by_its_listed_name() {
    // Arrange
    let declared = constraints();

    // Act
    let plan = plan_constraint_drop("orders", declared, "orders_pkey", false)
        .expect("the primary key is listed")
        .expect("plan");

    // Assert
    assert_eq!(plan.constrained_unique_fields, ["id"]);
    assert_eq!(plan.dropped_index.as_deref(), Some("orders_pkey"));
    assert!(plan.remaining_constraints[1].not_null);
    assert!(plan.remaining_constraints[1].unique);
}

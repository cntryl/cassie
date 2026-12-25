use crate::catalog::{Catalog, ConstraintCheck, ConstraintOperator, FieldConstraint};
use cassie_core::types::DataType;

const TABLE: &str = "postgres.public.items";

fn not_null(field: &str) -> FieldConstraint {
    let mut constraint = FieldConstraint::new(field);
    constraint.not_null = true;
    constraint
}

fn check(field: &str, value: i64) -> FieldConstraint {
    let mut constraint = FieldConstraint::new(field);
    constraint.check = Some(ConstraintCheck {
        field: field.to_owned(),
        field_cast: None,
        value_cast: None,
        operator: ConstraintOperator::Eq,
        value: serde_json::Value::from(value),
        bound_expression: None,
    });
    constraint
}

fn catalog(constraints: Vec<FieldConstraint>) -> Catalog {
    let catalog = Catalog::new();
    catalog.register_collection_with_constraints(
        TABLE,
        vec![("id".to_owned(), DataType::Int)],
        constraints,
    );
    catalog
}

#[test]
fn should_accept_staged_rows_until_a_rule_is_added() {
    // Arrange
    let recorded = catalog(vec![not_null("id"), check("id", 1)]);
    let (name, staged) = recorded.table_definition(TABLE).expect("published table");

    // Act
    let accepts = [
        vec![not_null("id"), check("id", 1)],
        vec![not_null("id")],
        vec![not_null("id"), check("id", 2)],
        vec![check("id", 1), not_null("id"), not_null("other")],
    ]
    .map(|constraints| {
        let (_, current) = catalog(constraints)
            .table_definition(TABLE)
            .expect("published table");
        current.accepts_rows_of(&staged)
    });

    // Assert
    assert_eq!(name, TABLE);
    assert_eq!(accepts, [true, true, false, false]);
}

#[test]
fn should_refuse_staged_rows_of_another_layout() {
    // Arrange
    let catalog = catalog(Vec::new());
    let (_, staged) = catalog.table_definition(TABLE).expect("published table");

    // Act
    catalog.set_row_type_revision(TABLE, 2);

    // Assert
    let (_, current) = catalog.table_definition(TABLE).expect("published table");
    assert!(!current.accepts_rows_of(&staged));
    assert!(catalog.table_definition("postgres.public.absent").is_none());
}

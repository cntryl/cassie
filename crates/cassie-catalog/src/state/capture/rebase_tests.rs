use cassie_sql::declarations::FieldConstraint;

use super::default_names_no_objects;

fn default_of(expression: &str, sequence: Option<&str>) -> FieldConstraint {
    let mut constraint = FieldConstraint::new("v");
    constraint.default_expression = Some(expression.to_owned());
    constraint.default_sequence = sequence.map(str::to_owned);
    constraint
}

#[test]
fn should_classify_only_closed_default_forms_as_object_free() {
    // Arrange
    let sequence = "example.projector_left.a_id_seq";
    let own_nextval = cassie_sql::sequence_default::canonical_nextval_expression(sequence);
    let other_nextval =
        cassie_sql::sequence_default::canonical_nextval_expression("example.other.seq");
    let cases = [
        (default_of("now()", None), true),
        (default_of("1 IS DISTINCT FROM 2", None), true),
        (default_of(&own_nextval, Some(sequence)), true),
        (default_of(&other_nextval, Some(sequence)), false),
        (default_of("lower('X')", None), false),
        (default_of("(now())", None), false),
    ];

    // Act
    let classified = cases
        .iter()
        .map(|(constraint, _)| default_names_no_objects(constraint))
        .collect::<Vec<_>>();

    // Assert
    let expected = cases.iter().map(|(_, free)| *free).collect::<Vec<_>>();
    assert_eq!(classified, expected);
}

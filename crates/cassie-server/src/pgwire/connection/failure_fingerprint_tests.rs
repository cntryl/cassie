use super::statement_shape;
use crate::sql::parse_statement;

#[test]
fn should_group_statement_shapes_without_sql_values() {
    // Arrange
    let first = parse_statement("SELECT id FROM private_orders WHERE token = 'secret_marker'")
        .expect("first select parses");
    let second = parse_statement("SELECT x FROM other_orders WHERE y = 'other_secret'")
        .expect("second select parses");
    let different = parse_statement("SELECT x FROM other_orders").expect("third select parses");

    // Act
    let first = statement_shape(&first);
    let second = statement_shape(&second);
    let different = statement_shape(&different);

    // Assert
    assert!(first.is_some());
    assert_eq!(first, second);
    assert_ne!(first, different);
}

#[test]
fn should_omit_fingerprints_for_opaque_statement_shapes() {
    // Arrange
    let statement = parse_statement("CREATE TABLE example (id INT PRIMARY KEY)")
        .expect("table declaration parses");

    // Act
    let fingerprint = statement_shape(&statement);

    // Assert
    assert_eq!(fingerprint, None);
}

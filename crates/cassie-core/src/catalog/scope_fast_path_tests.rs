//! The unquoted fast paths agree with the general identifier parser.
use super::{relation_database_name, split_identifier_path, split_quoted_identifier_path};

const UNQUOTED: [&str; 16] = [
    "orders",
    "  Orders ",
    "reporting.orders",
    " Tenant . REPORTING . Orders ",
    "tenant.reporting.orders.extra",
    "tenant..orders",
    ".orders",
    "orders.",
    "",
    "   ",
    "Tenant. CAFé",
    "a . b",
    "a.\tb.c",
    "a. .c",
    "DB.Schema.Name",
    "x.y.z.",
];

#[test]
fn should_split_unquoted_paths_as_the_general_parser_does() {
    // Arrange
    let expected = UNQUOTED.map(split_quoted_identifier_path);

    // Act
    let actual = UNQUOTED.map(split_identifier_path);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_name_the_database_of_unquoted_paths_as_the_general_parser_does() {
    // Arrange
    let expected = UNQUOTED.map(|raw| match split_quoted_identifier_path(raw) {
        Ok(parts) if parts.len() == 3 => Some(parts[0].clone()),
        _ => None,
    });

    // Act
    let actual = UNQUOTED.map(relation_database_name);

    // Assert
    assert_eq!(actual, expected);
    assert_eq!(
        relation_database_name(r#""Tenant.DB".reporting.orders"#),
        Some("Tenant.DB".to_owned())
    );
}

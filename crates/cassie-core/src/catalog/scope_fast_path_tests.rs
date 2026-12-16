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

#[test]
fn should_recognize_only_paths_the_canonical_spelling_keeps_unchanged() {
    // Arrange
    let quoted = [
        r#""Tenant".reporting.orders"#,
        r#"tenant."a b".orders"#,
        "tenant.reporting.orders",
        "tenant_db.public.café",
        "tenant.reporting.Orders",
        "tenant. reporting.orders",
        "tenant.reporting.orders\u{a0}",
        "a.b.c.d",
        "a.b",
        "a..c",
    ];
    let inputs = UNQUOTED.iter().chain(quoted.iter());

    // Act
    let recognized: Vec<(&str, bool)> = inputs
        .map(|raw| (*raw, super::is_canonical_relation_path(raw)))
        .collect();

    // Assert
    for (raw, canonical) in &recognized {
        let reparsed = match super::parse_name(raw) {
            Ok(super::ParsedName::DatabaseQualified {
                database,
                schema,
                name,
            }) => Some(super::canonical_relation_name(&database, &schema, &name)),
            _ => None,
        };
        if *canonical {
            assert_eq!(reparsed.as_deref(), Some(*raw), "{raw:?}");
        }
    }
    let accepted: Vec<&str> = recognized
        .iter()
        .filter_map(|(raw, canonical)| canonical.then_some(*raw))
        .collect();
    assert_eq!(
        accepted,
        ["tenant.reporting.orders", "tenant_db.public.café"]
    );
}

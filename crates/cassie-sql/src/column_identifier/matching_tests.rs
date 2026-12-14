use super::ColumnIdentifierPath;

/// Spellings that exercise every branch of the lookup keys: folding, quoting,
/// dots, inner whitespace, quotes, non-ASCII letters and qualified paths.
const SPELLINGS: &[&str] = &[
    "",
    "id",
    "ID",
    "Id",
    "user_id",
    "net_cents",
    "a.b",
    "A.b",
    "t.id",
    "T.ID",
    "db.s.t.id",
    "\"Id\"",
    "\"id\"",
    "\"a.b\"",
    "t.\"Id\"",
    "a b",
    "A B",
    " id ",
    "\"a\"\"b\"",
    "a\"b",
    "é",
    "É",
    "naïve",
    "NAÏVE",
];

#[test]
fn should_compare_stored_fields_as_their_keys_do() {
    // Arrange
    let pairs = SPELLINGS
        .iter()
        .flat_map(|a| SPELLINGS.iter().map(move |b| (*a, *b)));

    // Act
    let mismatches = pairs
        .filter(|(a, b)| {
            ColumnIdentifierPath::same_stored_field(a, b)
                != (ColumnIdentifierPath::stored_field_key(a)
                    == ColumnIdentifierPath::stored_field_key(b))
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[test]
fn should_match_a_reference_to_a_stored_field_as_their_keys_do() {
    // Arrange
    let pairs = SPELLINGS
        .iter()
        .flat_map(|a| SPELLINGS.iter().map(move |b| (*a, *b)));

    // Act
    let mismatches = pairs
        .filter(|(reference, stored)| {
            ColumnIdentifierPath::matches_stored_field(reference, stored)
                != (reference == stored
                    || ColumnIdentifierPath::reference_field_key(reference)
                        == ColumnIdentifierPath::stored_field_key(stored))
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[test]
fn should_match_a_path_to_a_field_name_as_their_keys_do() {
    // Arrange
    let paths = SPELLINGS
        .iter()
        .filter_map(|raw| ColumnIdentifierPath::parse(raw).ok())
        .collect::<Vec<_>>();

    // Act
    let mismatches = paths
        .iter()
        .flat_map(|path| SPELLINGS.iter().map(move |name| (path, *name)))
        .filter(|(path, name)| {
            path.matches_field_name(name)
                != (path.field_lookup_key()
                    == ColumnIdentifierPath::from_field_name(name).lookup_key())
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(
        paths.len() > SPELLINGS.len() / 2,
        "most spellings parse as paths"
    );
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

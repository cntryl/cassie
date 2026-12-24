//! Stored index expressions hold exact column names, not SQL spellings.
use super::{IndexKind, IndexMeta};
use crate::ast::Expr;
use std::collections::BTreeMap;

fn stored_column(name: &str) -> String {
    let column: Expr = Expr::Column(name.into());
    serde_json::to_string(&column).expect("expression")
}

fn index_over(column: &str) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: "t".into(),
        name: "t_i".into(),
        field: String::new(),
        fields: Vec::new(),
        expressions: vec![stored_column(column)],
        include_fields: Vec::new(),
        predicate: Some(stored_column(column)),
        kind: IndexKind::Scalar,
        unique: true,
        options: BTreeMap::new(),
    }
}

#[test]
fn should_rename_an_exact_column_name_in_a_stored_expression() {
    for (current, next) in [
        ("Mail", "eMail"),
        ("user mail", "a\"b"),
        ("a\"b", "select"),
        ("email", "Address"),
    ] {
        // Arrange
        let mut index = index_over(current);

        // Act
        let changed = index.rename_field(current, next);

        // Assert
        assert!(changed, "{current}");
        assert_eq!(index.expressions, vec![stored_column(next)], "{current}");
        assert_eq!(index.predicate, Some(stored_column(next)), "{current}");
    }
}

#[test]
fn should_keep_a_column_that_differs_only_in_case_when_renaming() {
    // Arrange
    let mut index = index_over("K");

    // Act
    let changed = index.rename_field("k", "other");

    // Assert
    assert!(!changed);
    assert_eq!(index.expressions, vec![stored_column("K")]);
}

#[test]
fn should_report_a_stored_expression_reference_only_for_the_exact_column() {
    // Arrange
    let mixed = index_over("Mail");
    let upper = index_over("K");

    // Act
    let uses_mixed = mixed.references_field("Mail");
    let uses_lower = upper.references_field("k");

    // Assert
    assert!(uses_mixed);
    assert!(!uses_lower);
}

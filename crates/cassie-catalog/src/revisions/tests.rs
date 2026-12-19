use std::sync::Arc;

use super::CatalogRevisions;
use cassie_sql::catalog_declarations::{IndexKind, IndexMeta};

fn index(name: &str) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: "items".to_owned(),
        name: name.to_owned(),
        field: "id".to_owned(),
        fields: vec!["id".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    }
}

#[test]
fn should_keep_newer_not_null_value_after_old_derivation() {
    // Arrange
    let revisions = CatalogRevisions::default();
    let mut newer_value = None;

    // Act
    let older = revisions.not_null_fields("items", || {
        revisions.bump_catalog_revision();
        let current = revisions.not_null_fields("items", || {
            std::collections::BTreeSet::from(["new".to_owned()])
        });
        newer_value = Some(Arc::clone(&current));
        std::collections::BTreeSet::from(["old".to_owned()])
    });
    let current = revisions.not_null_fields("items", || panic!("expected memo hit"));

    // Assert
    assert_eq!(
        older.iter().map(String::as_str).collect::<Vec<_>>(),
        ["old"]
    );
    assert_eq!(
        current.iter().map(String::as_str).collect::<Vec<_>>(),
        ["new"]
    );
    assert!(Arc::ptr_eq(
        newer_value.as_ref().expect("newer value"),
        &current
    ));
}

#[test]
fn should_keep_memo_after_maintenance_bump() {
    // Arrange
    let revisions = CatalogRevisions::default();
    let first = revisions.not_null_fields("items", || {
        std::collections::BTreeSet::from(["id".to_owned()])
    });

    // Act
    revisions.bump_maintenance_revision();
    let repeated = revisions.not_null_fields("items", || panic!("expected memo hit"));

    // Assert
    assert_eq!(revisions.version(), 1);
    assert_eq!(revisions.binding_revision(), 0);
    assert!(Arc::ptr_eq(&first, &repeated));
}

#[test]
fn should_isolate_detached_revision_memo() {
    // Arrange
    let revisions = CatalogRevisions::new(3, 7);
    let initial = revisions.query_indexes("items", || vec![index("source_idx")]);
    let detached = revisions.detached_at(5);

    // Act
    let detached_indexes = detached.query_indexes("items", || vec![index("detached_idx")]);
    let repeated = revisions.query_indexes("items", || panic!("expected memo hit"));

    // Assert
    assert_eq!(revisions.version(), 3);
    assert_eq!(detached.version(), 5);
    assert_eq!(detached.binding_revision(), 7);
    assert_eq!(initial[0].name, "source_idx");
    assert_eq!(detached_indexes[0].name, "detached_idx");
    assert!(Arc::ptr_eq(&initial, &repeated));
    assert!(!Arc::ptr_eq(&initial, &detached_indexes));
}

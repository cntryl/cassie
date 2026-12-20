//! Derived catalog metadata stays in step with each catalog's own maps.
use super::derived_metadata_derivations as derivations;
use crate::catalog::{Catalog, FieldConstraint, IndexKind, IndexMeta};
use cassie_core::types::DataType;

const TABLE: &str = "items";

fn catalog() -> Catalog {
    let catalog = Catalog::new();
    catalog.register_collection(
        TABLE,
        vec![
            ("id".to_owned(), DataType::BigInt),
            ("owner".to_owned(), DataType::BigInt),
        ],
    );
    catalog.register_index(index("items_id_idx", "id"));
    catalog
}

fn index(name: &str, field: &str) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: TABLE.to_owned(),
        name: name.to_owned(),
        field: field.to_owned(),
        fields: vec![field.to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    }
}

fn names(catalog: &Catalog) -> Vec<String> {
    catalog
        .list_query_indexes_with(TABLE, |_, _| Ok(false))
        .iter()
        .map(|index| index.name.clone())
        .collect()
}

#[test]
fn should_derive_query_indexes_once_per_binding_revision() {
    // Arrange
    let catalog = catalog();
    let before = derivations();

    // Act
    let first = catalog.list_query_indexes_with(TABLE, |_, _| Ok(false));
    let second = catalog.list_query_indexes_with(TABLE, |_, _| Ok(false));

    // Assert
    assert_eq!(derivations() - before, 1);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(names(&catalog), ["items_id_idx"]);
}

#[test]
fn should_rederive_query_indexes_after_an_index_is_registered() {
    // Arrange
    let catalog = catalog();
    let initial = names(&catalog);

    // Act
    catalog.register_index(index("items_owner_idx", "owner"));
    let registered = names(&catalog);
    catalog.unregister_index(TABLE, "items_id_idx");
    let unregistered = names(&catalog);

    // Assert
    assert_eq!(initial, ["items_id_idx"]);
    assert_eq!(registered, ["items_id_idx", "items_owner_idx"]);
    assert_eq!(unregistered, ["items_owner_idx"]);
}

#[test]
fn should_keep_a_detached_snapshots_indexes_apart_from_its_source() {
    // Arrange
    let source = catalog();
    let _ = names(&source);
    let snapshot = source.detached_transaction_snapshot();
    let _ = names(&snapshot);

    // Act
    snapshot.register_index(index("snapshot_owner_idx", "owner"));
    source.register_index(index("source_owner_idx", "owner"));

    // Assert
    assert_eq!(names(&snapshot), ["items_id_idx", "snapshot_owner_idx"]);
    assert_eq!(names(&source), ["items_id_idx", "source_owner_idx"]);
}

#[test]
fn should_rederive_not_null_fields_after_constraints_change() {
    // Arrange
    let catalog = catalog();
    let initial = catalog.not_null_fields(TABLE);
    let mut owner = FieldConstraint::new("owner");
    owner.not_null = true;

    // Act
    catalog.register_constraints(TABLE, vec![owner]);
    let constrained = catalog.not_null_fields(TABLE);
    let repeated = catalog.not_null_fields(TABLE);

    // Assert
    assert!(initial.is_empty(), "{initial:?}");
    assert_eq!(constrained.iter().collect::<Vec<_>>(), ["owner"]);
    assert!(std::sync::Arc::ptr_eq(&constrained, &repeated));
}

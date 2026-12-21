use std::collections::HashMap;

use cassie_core::catalog::scope::DatabaseMeta;
use cassie_core::catalog::storage_metadata::{CollectionMeta, NamespaceMeta};
use cassie_sql::catalog_declarations::ProjectionMeta;

use super::{stored_name, CatalogState};
use crate::CollectionSchema;

#[test]
fn should_isolate_detached_database_schema_revisions() {
    // Arrange
    let state = CatalogState::<()>::new();
    let database =
        DatabaseMeta::with_physical_family("orders", Some("primary".to_owned()), "midge-family-7");
    state.register_database(database.clone());
    state.schemas().write().insert(
        "orders.public.items".to_owned(),
        CollectionSchema::new("orders.public.items"),
    );
    let version = state.version();
    let binding_revision = state.binding_revision();

    // Act
    let snapshot = state.detached_at(version);
    let shared = state.clone();
    snapshot.database_map().write().remove("orders");
    snapshot.schemas().write().clear();
    snapshot.bump_maintenance_revision();

    // Assert
    assert!(state.database_map().read().contains_key("orders"));
    assert_eq!(state.get_database("orders"), Some(database));
    assert!(state.shares_schema_backing_with(&shared));
    assert!(!state.shares_schema_backing_with(&snapshot));
    assert_eq!(state.schemas().read().len(), 1);
    assert_eq!(snapshot.version(), version + 1);
    assert_eq!(snapshot.binding_revision(), binding_revision);
    assert_eq!(state.version(), version);
}

#[test]
fn should_preserve_exact_stored_identity_when_ambiguity_is_rejected() {
    // Arrange
    let entries = HashMap::from([
        ("orders.public.Users".to_owned(), true),
        ("orders.public.USERS".to_owned(), true),
    ]);

    // Act
    let exact = stored_name(&entries, "orders.public.Users", |eligible| *eligible);
    let ambiguous = stored_name(&entries, "users", |eligible| *eligible);

    // Assert
    assert_eq!(exact.as_deref(), Some("orders.public.Users"));
    assert_eq!(ambiguous, None);
}

#[test]
fn should_detach_portable_relation_namespaces_from_projection_maps() {
    // Arrange
    let state = CatalogState::<()>::new();
    state.collections().write().insert(
        "orders.public.items".to_owned(),
        CollectionMeta::new("orders.public.items", Some("items".to_owned())),
    );
    state.namespaces().write().insert(
        "orders.public".to_owned(),
        NamespaceMeta::new("orders.public", Some("public".to_owned())),
    );
    state.projections().write().insert(
        "orders.public.items".to_owned(),
        ProjectionMeta::new("orders.public.items", 1),
    );

    // Act
    let snapshot = state.detached_at(4);
    snapshot.collections().write().clear();
    snapshot.namespaces().write().clear();
    snapshot.projections().write().clear();

    // Assert
    assert_eq!(state.collections().read().len(), 1);
    assert_eq!(state.namespaces().read().len(), 1);
    assert_eq!(state.projections().read().len(), 1);
}

#[test]
fn should_report_shared_state_only_for_clones_of_the_same_live_maps() {
    // Arrange
    let state = CatalogState::<()>::new();
    let version = state.version();

    // Act
    let clone = state.clone();
    let detached = state.detached_at(version);
    let independent = CatalogState::<()>::new();

    // Assert
    assert!(state.shares_state_with(&clone));
    assert!(!state.shares_state_with(&detached));
    assert!(!state.shares_state_with(&independent));
}

#[test]
fn should_keep_a_replaced_map_private_to_the_state_that_replaced_it() {
    // Arrange
    let state = CatalogState::<()>::new();
    let database = DatabaseMeta::with_physical_family("orders", None, "midge-family-9");
    state.register_database(database);
    let mut clone = state.clone();

    // Act
    clone.replace_database_map(HashMap::new());

    // Assert
    assert!(state.database_exists("orders"));
    assert!(!clone.database_exists("orders"));
    assert!(!state.shares_state_with(&clone));
}

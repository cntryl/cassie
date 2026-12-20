use super::ObjectScope;
use crate::catalog::{Catalog, CollectionMeta};
use crate::LookupScope;
use cassie_core::types::object_id::FIRST_NORMAL_OBJECT_ID;
use cassie_core::types::ObjectIdKind;

const DATABASE: &str = "reviewdb";
const STORAGE_ID: u32 = 27;
const OID: u32 = FIRST_NORMAL_OBJECT_ID + STORAGE_ID;

fn lookup_scope(search_path: &[String]) -> LookupScope<'_> {
    LookupScope {
        database: DATABASE,
        search_path,
        enforce_database_scope: true,
    }
}

fn register_relation(catalog: &Catalog, name: &str, id: u32) {
    let mut collection = CollectionMeta::new(name, None);
    collection.storage_id = u64::from(id);
    catalog.register_collection_meta_with_constraints(collection, Vec::new(), Vec::new());
}

#[test]
fn should_choose_ascii_lowercase_order_for_duplicate_storage_ids() {
    // Arrange
    let catalog = Catalog::new();
    register_relation(&catalog, "reviewdb.public.aaron", STORAGE_ID + 1);
    register_relation(&catalog, r#"reviewdb.public."Zebra item""#, STORAGE_ID);
    register_relation(&catalog, r#"reviewdb.public."alpha item""#, STORAGE_ID);
    let search_path = ["public".to_owned()];
    let scope = ObjectScope::new(&catalog, lookup_scope(&search_path));

    // Act
    let canonical = scope.relation_canonical_name(OID);

    // Assert
    assert_eq!(
        canonical.as_deref(),
        Some(r#"reviewdb.public."alpha item""#)
    );
}

#[test]
fn should_keep_collection_order_for_equal_ascii_lowercase_names() {
    // Arrange
    let catalog = Catalog::new();
    register_relation(&catalog, r#"reviewdb.public."Folded name""#, STORAGE_ID);
    register_relation(&catalog, r#"reviewdb.public."folded name""#, STORAGE_ID);
    let ordered = catalog.list_collections_canonical();
    let search_path = ["public".to_owned()];
    let scope = ObjectScope::new(&catalog, lookup_scope(&search_path));

    // Act
    let canonical = scope.relation_canonical_name(OID);

    // Assert
    assert_eq!(ordered.len(), 2);
    assert_eq!(canonical.as_deref(), Some(ordered[0].name.as_str()));
}

#[test]
fn should_reject_a_foreign_relation_selected_by_shared_storage_id() {
    // Arrange
    let catalog = Catalog::new();
    catalog.register_database(DATABASE, None);
    catalog.register_database("foreign_db", None);
    register_relation(&catalog, "foreign_db.public.alpha", STORAGE_ID);
    register_relation(&catalog, "reviewdb.public.alpha", STORAGE_ID);
    let search_path = ["public".to_owned()];
    let scope = ObjectScope::new(&catalog, lookup_scope(&search_path));

    // Act
    let canonical = scope.relation_canonical_name(OID);

    // Assert
    assert_eq!(canonical, None);
}

#[test]
fn should_resolve_a_legacy_relation_given_an_empty_database_catalog() {
    // Arrange
    let catalog = Catalog::new();
    register_relation(&catalog, "legacy_entry", STORAGE_ID);
    let search_path = ["public".to_owned()];
    let scope = ObjectScope::new(&catalog, lookup_scope(&search_path));

    // Act
    let unscoped_resolution = scope.resolve(ObjectIdKind::RegClass, "legacy_entry");
    let unscoped_canonical = scope.relation_canonical_name(OID);
    catalog.register_database("other_db", None);
    let scoped_resolution = scope.resolve(ObjectIdKind::RegClass, "legacy_entry");
    let scoped_canonical = scope.relation_canonical_name(OID);

    // Assert
    assert_eq!(unscoped_resolution, Ok(Some(OID)));
    assert_eq!(
        unscoped_canonical.as_deref(),
        Some("reviewdb.public.legacy_entry")
    );
    assert_eq!(scoped_resolution, Ok(None));
    assert_eq!(scoped_canonical, None);
}

use super::*;
use crate::catalog::{CollectionMeta, DomainTypeMeta, DOMAIN_TYPE_FORMAT_VERSION};
use crate::user_types::UserType;
use cassie_core::types::composite::CompositeRef;
use cassie_core::types::DataType;

fn catalog_with_tables(tables: &[(&str, u64)]) -> Catalog {
    let catalog = Catalog::new();
    for (name, row_type_id) in tables {
        let mut meta = CollectionMeta::new(format!("cassie.public.{name}"), None);
        meta.storage_id = *row_type_id;
        meta.row_type_object_id = *row_type_id + 1;
        meta.row_array_object_id = *row_type_id + 2;
        catalog.register_collection_meta_with_constraints(
            meta,
            vec![
                ("id".to_string(), DataType::Int),
                ("name".to_string(), DataType::Text),
            ],
            Vec::new(),
        );
    }
    catalog
}

fn catalog_with_table(row_type_id: u64) -> Catalog {
    catalog_with_tables(&[("items", row_type_id)])
}

#[test]
fn should_derive_the_row_type_fields_from_the_table_columns() {
    // Arrange
    let catalog = catalog_with_table(7);

    // Act
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Assert
    let names = descriptor
        .fields
        .iter()
        .map(|field| field.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["id", "name"]);
    assert_eq!(descriptor.name, "items");
}

#[test]
fn should_use_the_persisted_allocator_identities_for_the_row_type() {
    // Arrange
    let catalog = catalog_with_table(7);

    // Act
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Assert
    assert_eq!(
        descriptor.oid,
        cassie_core::catalog::object_identity::normal_oid(8).unwrap()
    );
    assert_eq!(
        descriptor.array_oid,
        cassie_core::catalog::object_identity::normal_oid(9).unwrap()
    );
}

#[test]
fn should_give_different_tables_different_row_type_oids() {
    // Arrange
    let catalog = catalog_with_tables(&[("items", 10), ("orders", 20)]);

    // Act
    let items =
        crate::user_types::relation_row_type(&catalog, "cassie.public.items", true).expect("items");
    let orders = crate::user_types::relation_row_type(&catalog, "cassie.public.orders", true)
        .expect("orders");

    // Assert
    assert_ne!(items.oid, orders.oid);
}

#[test]
fn should_keep_row_type_oids_out_of_the_hashed_relation_range() {
    // Arrange
    let catalog = catalog_with_table(7);

    // Act
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Assert
    assert!(descriptor.oid < 0x8000_0000);
    assert!(descriptor.array_oid < 0x8000_0000);
}

#[test]
fn should_find_a_row_type_by_oid() {
    // Arrange
    let catalog = catalog_with_table(7);
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Act
    let by_type = crate::user_types::relation_row_type_by_oid(&catalog, descriptor.oid);

    // Assert
    assert_eq!(by_type.map(|found| found.2), Some(false));
}

#[test]
fn should_find_the_array_row_type_by_oid() {
    // Arrange
    let catalog = catalog_with_table(7);
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Act
    let by_array = crate::user_types::relation_row_type_by_oid(&catalog, descriptor.array_oid);

    // Assert
    assert_eq!(by_array.map(|found| found.2), Some(true));
}

#[test]
fn should_follow_the_recorded_revision_of_the_row_type() {
    // Arrange
    let catalog = catalog_with_table(7);
    catalog.set_row_type_revision("cassie.public.items", 5);

    // Act
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Assert
    assert_eq!(descriptor.revision, 5);
}

fn revision(catalog: &Catalog, table: &str) -> u64 {
    catalog
        .get_collection(table)
        .expect("registered table")
        .row_type_revision
}

#[test]
fn should_keep_the_highest_revision_when_an_older_alteration_ends_last() {
    // Arrange
    let catalog = catalog_with_table(7);
    catalog.raise_row_type_revision("cassie.public.items", 7, 3);

    // Act
    catalog.raise_row_type_revision("cassie.public.items", 7, 2);

    // Assert
    assert_eq!(revision(&catalog, "cassie.public.items"), 3);
}

#[test]
fn should_raise_the_revision_of_a_table_that_lost_its_name_to_another() {
    // Arrange
    let catalog = catalog_with_tables(&[("items", 10), ("orders", 20)]);

    // Act
    catalog.raise_row_type_revision("cassie.public.items", 20, 4);

    // Assert
    assert_eq!(revision(&catalog, "cassie.public.items"), 1);
    assert_eq!(revision(&catalog, "cassie.public.orders"), 4);
}

#[test]
fn should_resolve_a_table_name_through_the_search_order() {
    // Arrange
    let catalog = catalog_with_table(7);

    // Act
    let resolved =
        crate::user_types::resolve_relation_row_type(&catalog, "cassie", &["public"], "items");

    // Assert
    assert!(resolved.is_some());
}

#[test]
fn should_not_resolve_a_missing_table_as_a_row_type() {
    // Arrange
    let catalog = catalog_with_table(7);

    // Act
    let resolved =
        crate::user_types::resolve_relation_row_type(&catalog, "cassie", &["public"], "nothing");

    // Assert
    assert!(resolved.is_none());
}

#[test]
fn should_not_derive_a_row_type_for_a_table_without_allocated_identities() {
    // Arrange
    let catalog = Catalog::new();
    catalog.register_collection(
        "cassie.public.items",
        vec![("id".to_string(), DataType::Int)],
    );

    // Act
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true);

    // Assert
    assert!(descriptor.is_none());
}

#[test]
fn should_resolve_an_unscoped_public_row_type_without_a_database_catalog() {
    // Arrange
    let catalog = Catalog::new();
    register_table(&catalog, "items", 7);

    // Act
    let resolved = crate::user_types::resolve_user_type(&catalog, "cassie", &[], "public.items");

    // Assert
    assert!(matches!(resolved, Some(UserType::RowType(_))));
}

#[test]
fn should_build_row_type_fields_from_live_domain_descriptors() {
    // Arrange
    let catalog = Catalog::new();
    let domain = DomainTypeMeta {
        format_version: DOMAIN_TYPE_FORMAT_VERSION,
        database: "cassie".to_owned(),
        name: "cassie.public.label_domain".to_owned(),
        object_id: 70,
        array_object_id: 71,
        owner_oid: 10,
        revision: 1,
        base: DataType::Text,
        not_null: false,
        default: None,
        checks: Vec::new(),
    };
    catalog.register_domain_type(domain.clone());
    let mut table = CollectionMeta::new("cassie.public.items", None);
    table.storage_id = 7;
    table.row_type_object_id = 8;
    table.row_array_object_id = 9;
    catalog.register_collection_meta_with_constraints(
        table,
        vec![("label".to_owned(), DataType::Domain(domain.descriptor()))],
        Vec::new(),
    );
    let mut updated_domain = domain;
    updated_domain.revision = 2;
    updated_domain.not_null = true;
    catalog.register_domain_type(updated_domain);

    // Act
    let descriptor = crate::user_types::relation_row_type(&catalog, "cassie.public.items", true)
        .expect("row type");

    // Assert
    let DataType::Domain(field_domain) = &descriptor.fields[0].data_type else {
        panic!("row field should retain the live domain descriptor");
    };
    assert_eq!(field_domain.revision, 2);
    assert!(field_domain.not_null);
}

fn register_table(catalog: &Catalog, canonical: &str, storage_id: u64) {
    let mut meta = CollectionMeta::new(canonical.to_string(), None);
    meta.storage_id = storage_id;
    meta.row_type_object_id = storage_id + 1;
    meta.row_array_object_id = storage_id + 2;
    catalog.register_collection_meta_with_constraints(
        meta,
        vec![("id".to_string(), DataType::Int)],
        Vec::new(),
    );
}

#[test]
fn should_list_one_row_type_per_table_when_two_schemas_share_a_table_name() {
    // Arrange
    let catalog = Catalog::new();
    register_table(&catalog, "cassie.public.t1", 10);
    register_table(&catalog, "cassie.s1.t1", 20);

    // Act
    let listed = crate::user_types::list_relation_row_types(&catalog, Some("cassie"));

    // Assert
    let identities = listed
        .iter()
        .map(|(table, storage_id, descriptor)| (table.as_str(), *storage_id, descriptor.oid))
        .collect::<Vec<_>>();
    assert_eq!(
        identities,
        vec![
            (
                "cassie.public.t1",
                10,
                cassie_core::catalog::object_identity::normal_oid(11).unwrap_or(0)
            ),
            (
                "cassie.s1.t1",
                20,
                cassie_core::catalog::object_identity::normal_oid(21).unwrap_or(0)
            ),
        ]
    );
}

#[test]
fn should_list_only_the_row_types_of_the_requested_database() {
    // Arrange
    let catalog = Catalog::new();
    register_table(&catalog, "cassie.public.rt", 10);
    register_table(&catalog, "otherdb.public.elsewhere", 20);

    // Act
    let current = crate::user_types::list_relation_row_types(&catalog, Some("cassie"));
    let other = crate::user_types::list_relation_row_types(&catalog, Some("otherdb"));

    // Assert
    let tables = |listed: &[(String, u64, CompositeRef)]| {
        listed
            .iter()
            .map(|(table, _, _)| table.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(tables(&current), vec!["cassie.public.rt".to_string()]);
    assert_eq!(tables(&other), vec!["otherdb.public.elsewhere".to_string()]);
}

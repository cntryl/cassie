use std::collections::HashMap;

use cassie_core::catalog::composite_type::CompositeTypeMeta;
use cassie_core::catalog::domain_type::DomainTypeMeta;
use cassie_core::catalog::enum_type::EnumTypeMeta;
use cassie_core::catalog::storage_metadata::CollectionMeta;

use super::{resolve_relation_row_type, resolve_user_type, UserType, UserTypeLookup};
use crate::CollectionSchema;

#[derive(Default)]
struct ExactLookup {
    collections: HashMap<String, CollectionMeta>,
    schemas: HashMap<String, CollectionSchema>,
}

impl UserTypeLookup for ExactLookup {
    fn enum_type(&self, _canonical_name: &str) -> Option<EnumTypeMeta> {
        None
    }

    fn composite_type(&self, _canonical_name: &str) -> Option<CompositeTypeMeta> {
        None
    }

    fn domain_type(&self, _canonical_name: &str) -> Option<DomainTypeMeta> {
        None
    }

    fn domain_type_by_oid(&self, _oid: u32) -> Option<DomainTypeMeta> {
        None
    }

    fn domain_type_by_array_oid(&self, _oid: u32) -> Option<DomainTypeMeta> {
        None
    }

    fn enum_type_by_oid(&self, _oid: u32) -> Option<EnumTypeMeta> {
        None
    }

    fn enum_type_by_array_oid(&self, _oid: u32) -> Option<EnumTypeMeta> {
        None
    }

    fn composite_type_by_oid(&self, _oid: u32) -> Option<CompositeTypeMeta> {
        None
    }

    fn composite_type_by_array_oid(&self, _oid: u32) -> Option<CompositeTypeMeta> {
        None
    }

    fn collection(&self, canonical_name: &str) -> Option<CollectionMeta> {
        self.collections.get(canonical_name).cloned()
    }

    fn collection_schema(&self, collection: &str) -> Option<CollectionSchema> {
        self.schemas.get(collection).cloned()
    }

    fn collections_canonical(&self) -> Vec<CollectionMeta> {
        let mut collections = self.collections.values().cloned().collect::<Vec<_>>();
        collections.sort_by(|left, right| left.name.cmp(&right.name));
        collections
    }

    fn database_catalog_is_empty(&self) -> bool {
        true
    }
}

#[test]
fn should_limit_public_unscoped_fallback_to_user_type_resolution() {
    // Arrange
    let mut lookup = ExactLookup::default();
    let mut collection = CollectionMeta::new("items", None);
    collection.storage_id = 1;
    collection.row_type_object_id = 2;
    collection.row_array_object_id = 3;
    lookup
        .collections
        .insert(collection.name.clone(), collection);
    lookup
        .schemas
        .insert("items".to_owned(), CollectionSchema::new("items"));

    // Act
    let relation_lookup = resolve_relation_row_type(&lookup, "db", &[], "public.items");
    let type_lookup = resolve_user_type(&lookup, "db", &[], "public.items");

    // Assert
    assert!(relation_lookup.is_none());
    assert!(matches!(type_lookup, Some(UserType::RowType(_))));
}

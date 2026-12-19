//! Engine-owned storage reads for shared user type lookup.
//!
//! The common search, array and descriptor rules live in
//! `cassie_catalog::user_types`; this adapter reads Cassie's concrete maps.

use super::{local_name, Catalog, DomainTypeMeta, EnumTypeMeta};
use crate::types::DataType;
use cassie_catalog::user_types::UserTypeLookup;
use cassie_catalog::CollectionSchema;
use cassie_core::catalog::composite_type::CompositeTypeMeta;
use cassie_core::catalog::storage_metadata::CollectionMeta;

impl UserTypeLookup for Catalog {
    fn enum_type(&self, canonical_name: &str) -> Option<EnumTypeMeta> {
        self.get_enum_type(canonical_name)
    }

    fn composite_type(&self, canonical_name: &str) -> Option<CompositeTypeMeta> {
        self.get_composite_type(canonical_name)
    }

    fn domain_type(&self, canonical_name: &str) -> Option<DomainTypeMeta> {
        self.get_domain_type(canonical_name)
    }

    fn domain_type_by_oid(&self, oid: u32) -> Option<DomainTypeMeta> {
        self.get_domain_type_by_oid(oid)
    }

    fn domain_type_by_array_oid(&self, oid: u32) -> Option<DomainTypeMeta> {
        self.get_domain_type_by_array_oid(oid)
    }

    fn enum_type_by_oid(&self, oid: u32) -> Option<EnumTypeMeta> {
        self.get_enum_type_by_oid(oid)
    }

    fn enum_type_by_array_oid(&self, oid: u32) -> Option<EnumTypeMeta> {
        self.get_enum_type_by_array_oid(oid)
    }

    fn composite_type_by_oid(&self, oid: u32) -> Option<CompositeTypeMeta> {
        self.get_composite_type_by_oid(oid)
    }

    fn composite_type_by_array_oid(&self, oid: u32) -> Option<CompositeTypeMeta> {
        self.get_composite_type_by_array_oid(oid)
    }

    fn collection(&self, canonical_name: &str) -> Option<CollectionMeta> {
        self.get_collection(canonical_name)
    }

    fn collection_schema(&self, collection: &str) -> Option<CollectionSchema> {
        self.get_schema(collection)
    }

    fn collections_canonical(&self) -> Vec<CollectionMeta> {
        self.list_collections_canonical()
    }

    fn database_catalog_is_empty(&self) -> bool {
        self.list_databases().is_empty()
    }
}

/// Whether `data_type` is, contains, wraps or arrays the user type `oid`.
fn data_type_uses(data_type: &DataType, oid: u32) -> bool {
    match data_type {
        DataType::Composite(descriptor) => {
            descriptor.oid == oid
                || descriptor
                    .fields
                    .iter()
                    .any(|field| data_type_uses(&field.data_type, oid))
        }
        DataType::Domain(descriptor) => {
            descriptor.oid == oid || data_type_uses(&descriptor.base, oid)
        }
        DataType::Enum(descriptor) => descriptor.oid == oid,
        DataType::Array(inner) => data_type_uses(inner, oid),
        _ => false,
    }
}

impl Catalog {
    /// Functions and procedures whose arguments, or result, use the user type
    /// `oid`: each keeps the type alive (`2BP01` on `DROP`), as in PostgreSQL.
    /// Pairs the routine's stored name with the dependency detail phrase.
    #[must_use]
    pub fn routine_dependents_on_type(&self, oid: u32) -> Vec<(String, String)> {
        let functions = self.list_functions().into_iter().filter_map(|function| {
            (data_type_uses(&function.return_type, oid)
                || function
                    .args
                    .iter()
                    .any(|argument| data_type_uses(&argument.data_type, oid)))
            .then(|| {
                let phrase = format!("function {}", local_name(&function.name));
                (function.name, phrase)
            })
        });
        let procedures = self.list_procedures().into_iter().filter_map(|procedure| {
            procedure
                .args
                .iter()
                .any(|argument| data_type_uses(&argument.data_type, oid))
                .then(|| {
                    let phrase = format!("procedure {}", local_name(&procedure.name));
                    (procedure.name, phrase)
                })
        });
        functions.chain(procedures).collect()
    }
}

#[cfg(test)]
#[path = "user_type_resolution_tests.rs"]
mod tests;

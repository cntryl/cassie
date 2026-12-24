//! Shared user-defined type identity and name resolution.
//!
//! This module owns the common walk across enum, composite, domain and table
//! row types. Engine catalogs provide typed lookups with borrowed names while
//! retaining ownership of their concrete maps and synchronization.

use cassie_core::catalog::composite_type::CompositeTypeMeta;
use cassie_core::catalog::domain_type::DomainTypeMeta;
use cassie_core::catalog::enum_type::EnumTypeMeta;
use cassie_core::catalog::object_identity::normal_oid;
use cassie_core::catalog::scope::{
    canonical_identifier_component, canonical_relation_name, local_name, parse_name,
    relation_database_name, ParsedName, DEFAULT_SCHEMA,
};
use cassie_core::catalog::storage_metadata::CollectionMeta;
use cassie_core::types::composite::{CompositeField, CompositeRef, CompositeType};
use cassie_core::types::{row_identity::is_row_identity_column, DataType};

use crate::object_identity::quote_identifier;
use crate::CollectionSchema;

/// The user-defined type a name denotes.
#[derive(Clone)]
pub enum UserType {
    /// A user-defined enum type.
    Enum(EnumTypeMeta),
    /// A named record type that is not a table row type.
    Composite(CompositeTypeMeta),
    /// A constrained alias of a base type.
    Domain(DomainTypeMeta),
    /// The row type every table owns.
    RowType(CompositeRef),
}

impl UserType {
    /// `pg_type.oid` of the type.
    #[must_use]
    pub fn type_oid(&self) -> u32 {
        match self {
            Self::Enum(metadata) => metadata.type_oid(),
            Self::Composite(metadata) => metadata.type_oid(),
            Self::Domain(metadata) => metadata.type_oid(),
            Self::RowType(descriptor) => descriptor.oid,
        }
    }

    /// `pg_type.oid` of the type's `_name` array type.
    #[must_use]
    pub fn array_oid(&self) -> u32 {
        match self {
            Self::Enum(metadata) => metadata.array_oid(),
            Self::Composite(metadata) => metadata.array_oid(),
            Self::Domain(metadata) => metadata.array_oid(),
            Self::RowType(descriptor) => descriptor.array_oid,
        }
    }

    /// The schema-local name the type is stored under.
    #[must_use]
    pub fn local_name(&self) -> String {
        match self {
            Self::Enum(metadata) => metadata.local_name(),
            Self::Composite(metadata) => metadata.local_name(),
            Self::Domain(metadata) => metadata.local_name(),
            Self::RowType(descriptor) => descriptor.name.clone(),
        }
    }
}

/// Borrowed-key reads needed by shared user type lookup.
///
/// Implementations keep their map ownership, locks and storage details local.
/// The names passed to these methods are borrowed for the duration of each
/// read; returned metadata is owned so no catalog guard escapes the adapter.
pub trait UserTypeLookup {
    /// The enum stored under `canonical_name`, if present.
    fn enum_type(&self, canonical_name: &str) -> Option<EnumTypeMeta>;

    /// The composite type stored under `canonical_name`, if present.
    fn composite_type(&self, canonical_name: &str) -> Option<CompositeTypeMeta>;

    /// The domain stored under `canonical_name`, if present.
    fn domain_type(&self, canonical_name: &str) -> Option<DomainTypeMeta>;

    /// The domain whose type OID is `oid`, if present.
    fn domain_type_by_oid(&self, oid: u32) -> Option<DomainTypeMeta>;

    /// The domain whose array type OID is `oid`, if present.
    fn domain_type_by_array_oid(&self, oid: u32) -> Option<DomainTypeMeta>;

    /// The enum whose type OID is `oid`, if present.
    fn enum_type_by_oid(&self, oid: u32) -> Option<EnumTypeMeta>;

    /// The enum whose array type OID is `oid`, if present.
    fn enum_type_by_array_oid(&self, oid: u32) -> Option<EnumTypeMeta>;

    /// The composite whose type OID is `oid`, if present.
    fn composite_type_by_oid(&self, oid: u32) -> Option<CompositeTypeMeta>;

    /// The composite whose array type OID is `oid`, if present.
    fn composite_type_by_array_oid(&self, oid: u32) -> Option<CompositeTypeMeta>;

    /// The collection stored under `canonical_name`, if present.
    fn collection(&self, canonical_name: &str) -> Option<CollectionMeta>;

    /// The column declarations associated with `collection`, if present.
    fn collection_schema(&self, collection: &str) -> Option<CollectionSchema>;

    /// Collection metadata in canonical name order.
    fn collections_canonical(&self) -> Vec<CollectionMeta>;

    /// Whether no database catalog is registered.
    fn database_catalog_is_empty(&self) -> bool;
}

/// Returns the row descriptor of `canonical_name`.
#[must_use]
pub fn relation_row_type<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    canonical_name: &str,
    constrained: bool,
) -> Option<CompositeRef> {
    let collection = lookup.collection(canonical_name)?;
    let schema = lookup.collection_schema(canonical_name)?;
    row_descriptor(lookup, &collection, &schema, constrained)
}

/// Returns the descriptor of `canonical_name` with domain columns flattened.
#[must_use]
pub fn relation_row_type_unconstrained<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    canonical_name: &str,
) -> Option<CompositeRef> {
    relation_row_type(lookup, canonical_name, false)
}

/// Resolves `raw` as a table name using `search_order` and returns its row type.
#[must_use]
pub fn resolve_relation_row_type<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    search_order: &[&str],
    raw: &str,
) -> Option<CompositeRef> {
    let exact = |stored: &str| {
        lookup
            .collection(stored)
            .filter(|collection| collection.name.eq_ignore_ascii_case(stored))
            .and_then(|_| relation_row_type(lookup, stored, true))
    };
    match parse_name(raw).ok()? {
        ParsedName::Unqualified(name) => search_order
            .iter()
            .find_map(|schema| {
                relation_row_type(
                    lookup,
                    &canonical_relation_name(database, schema, &name),
                    true,
                )
            })
            .or_else(|| exact(&name)),
        ParsedName::SchemaQualified { schema, name } => relation_row_type(
            lookup,
            &canonical_relation_name(database, &schema, &name),
            true,
        )
        .or_else(|| exact(&format!("{schema}.{name}"))),
        ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } => relation_row_type(
            lookup,
            &canonical_relation_name(&database, &schema, &name),
            true,
        ),
    }
}

/// The user-defined type named `name` in `schema` of `database`.
#[must_use]
fn user_type_in_schema<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    schema: &str,
    name: &str,
) -> Option<UserType> {
    let canonical = canonical_relation_name(database, schema, name);
    lookup
        .enum_type(&canonical)
        .map(UserType::Enum)
        .or_else(|| lookup.composite_type(&canonical).map(UserType::Composite))
        .or_else(|| lookup.domain_type(&canonical).map(UserType::Domain))
        .or_else(|| relation_row_type(lookup, &canonical, true).map(UserType::RowType))
}

/// The first schema of `search_order` that holds a type named `name`.
#[must_use]
fn first_user_type_on_path<'path, L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    search_order: &[&'path str],
    name: &str,
) -> Option<(&'path str, UserType)> {
    search_order.iter().find_map(|schema| {
        user_type_in_schema(lookup, database, schema, name).map(|found| (*schema, found))
    })
}

/// Resolves a type name through one shared walk across every user type family.
///
/// An unqualified name denotes the type in the first schema on `search_order`
/// holding any user type of that name. Qualified names identify that schema
/// directly. Unscoped catalogs also recognize stored table names and the
/// implicit `public` spelling used by their row types.
#[must_use]
pub fn resolve_user_type<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    search_order: &[&str],
    raw: &str,
) -> Option<UserType> {
    match parse_name(raw).ok()? {
        ParsedName::Unqualified(name) => {
            first_user_type_on_path(lookup, database, search_order, &name)
                .map(|(_, found)| found)
                .or_else(|| {
                    resolve_relation_row_type(lookup, database, &[], raw).map(UserType::RowType)
                })
        }
        ParsedName::SchemaQualified { schema, name } => {
            user_type_in_schema(lookup, database, &schema, &name)
                .or_else(|| {
                    resolve_relation_row_type(lookup, database, &[], raw).map(UserType::RowType)
                })
                .or_else(|| {
                    (schema == DEFAULT_SCHEMA)
                        .then(|| resolve_relation_row_type(lookup, database, &[], &name))
                        .flatten()
                        .map(UserType::RowType)
                })
        }
        ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } => user_type_in_schema(lookup, &database, &schema, &name),
    }
}

/// Resolves a parsed SQL identifier and returns its scalar or array type OID.
///
/// `schema` and `name` are identifier values from the SQL identifier parser.
/// `array` selects the matching array type OID. An unprefixed catalog array
/// name such as `_record` resolves to the array OID of `record`.
#[must_use]
pub fn resolve_user_type_identifier<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    search_order: &[&str],
    schema: Option<&str>,
    name: &str,
    array: bool,
) -> Option<u32> {
    let resolve = |name: &str| {
        let raw = schema
            .into_iter()
            .chain(std::iter::once(name))
            .map(canonical_identifier_component)
            .collect::<Vec<_>>()
            .join(".");
        resolve_user_type(lookup, database, search_order, &raw)
            .filter(|found| found.local_name() == name)
    };
    if let Some(found) = resolve(name) {
        return Some(if array {
            found.array_oid()
        } else {
            found.type_oid()
        });
    }
    name.strip_prefix('_')
        .filter(|element| !array && !element.is_empty())
        .and_then(resolve)
        .map(|element| element.array_oid())
}

/// Schema, local name and array status of the user type with `oid`.
#[must_use]
pub fn user_type_parts<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    oid: u32,
) -> Option<(String, String, bool)> {
    if let Some(metadata) = lookup.composite_type_by_oid(oid) {
        return Some((metadata.schema_name(), metadata.local_name(), false));
    }
    if let Some(metadata) = lookup.composite_type_by_array_oid(oid) {
        return Some((metadata.schema_name(), metadata.local_name(), true));
    }
    if let Some(metadata) = lookup.domain_type_by_oid(oid) {
        return Some((metadata.schema_name(), metadata.local_name(), false));
    }
    if let Some(metadata) = lookup.domain_type_by_array_oid(oid) {
        return Some((metadata.schema_name(), metadata.local_name(), true));
    }
    if let Some(metadata) = lookup.enum_type_by_oid(oid) {
        return Some((metadata.schema_name(), metadata.local_name(), false));
    }
    if let Some(metadata) = lookup.enum_type_by_array_oid(oid) {
        return Some((metadata.schema_name(), metadata.local_name(), true));
    }
    let (table, _, is_array) = relation_row_type_by_oid(lookup, oid)?;
    let (schema, name) = stored_relation_parts(lookup, database, &table)?;
    Some((schema, name, is_array))
}

/// `regtype` output for a user type, qualified when `search_order` hides it.
#[must_use]
pub fn user_type_label<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    search_order: &[&str],
    oid: u32,
) -> Option<String> {
    let (schema, local, is_array) = user_type_parts(lookup, database, oid)?;
    let name = if user_type_is_visible(lookup, database, search_order, &schema, &local) {
        quote_identifier(&local)
    } else {
        format!("{}.{}", quote_identifier(&schema), quote_identifier(&local))
    };
    Some(format!("{name}{}", if is_array { "[]" } else { "" }))
}

/// Schema and local name of a stored relation if it belongs to `database`.
///
/// Unscoped names are available only when no database catalog is registered.
#[must_use]
pub fn stored_relation_parts<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    stored: &str,
) -> Option<(String, String)> {
    match parse_name(stored).ok()? {
        ParsedName::DatabaseQualified {
            database: stored_database,
            schema,
            name,
        } => stored_database
            .eq_ignore_ascii_case(database)
            .then_some((schema, name)),
        ParsedName::SchemaQualified { schema, name } if lookup.database_catalog_is_empty() => {
            Some((schema, name))
        }
        ParsedName::Unqualified(name) if lookup.database_catalog_is_empty() => {
            Some((DEFAULT_SCHEMA.to_owned(), name))
        }
        _ => None,
    }
}

/// Whether `schema.local` is the first matching user type on `search_order`.
#[must_use]
pub(crate) fn user_type_is_visible<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: &str,
    search_order: &[&str],
    schema: &str,
    local: &str,
) -> bool {
    first_user_type_on_path(lookup, database, search_order, local).map_or_else(
        || {
            lookup.database_catalog_is_empty()
                && search_order
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(schema))
        },
        |(first, _)| first.eq_ignore_ascii_case(schema),
    )
}

/// Row type and array identities for `oid`, with whether it is an array type.
#[must_use]
pub fn relation_row_type_by_oid<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    oid: u32,
) -> Option<(String, CompositeRef, bool)> {
    lookup
        .collections_canonical()
        .into_iter()
        .find_map(|collection| {
            let descriptor = relation_row_type(lookup, &collection.name, true)?;
            if descriptor.oid == oid {
                Some((collection.name, descriptor, false))
            } else if descriptor.array_oid == oid {
                Some((collection.name, descriptor, true))
            } else {
                None
            }
        })
}

/// Row type descriptors for every table of `database`.
#[must_use]
pub fn list_relation_row_types<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    database: Option<&str>,
) -> Vec<(String, u64, CompositeRef)> {
    let scoped = !lookup.database_catalog_is_empty();
    let mut types = lookup
        .collections_canonical()
        .into_iter()
        .filter(|collection| {
            database.is_none_or(|database| {
                relation_database_name(&collection.name)
                    .map_or(!scoped, |name| name.eq_ignore_ascii_case(database))
            })
        })
        .filter_map(|collection| {
            relation_row_type(lookup, &collection.name, true)
                .map(|descriptor| (collection.name, collection.storage_id, descriptor))
        })
        .collect::<Vec<_>>();
    types.sort_by(|left, right| left.0.cmp(&right.0));
    types
}

fn row_descriptor<L: UserTypeLookup + ?Sized>(
    lookup: &L,
    collection: &CollectionMeta,
    schema: &CollectionSchema,
    constrained: bool,
) -> Option<CompositeRef> {
    if collection.row_type_object_id == 0 || collection.row_array_object_id == 0 {
        return None;
    }
    let fields = schema
        .fields
        .iter()
        .filter(|field| !is_row_identity_column(&field.name))
        .map(|field| CompositeField {
            name: field.name.clone(),
            data_type: match field.domain.as_ref().filter(|_| constrained) {
                Some(snapshot) => DataType::Domain(
                    lookup
                        .domain_type_by_oid(snapshot.oid)
                        .map_or_else(|| snapshot.clone(), |metadata| metadata.descriptor()),
                ),
                None => field.data_type.clone(),
            },
        })
        .collect();
    Some(CompositeRef::new(CompositeType {
        oid: normal_oid(collection.row_type_object_id)?,
        array_oid: normal_oid(collection.row_array_object_id)?,
        qualified_name: collection.name.clone(),
        name: local_name(&collection.name),
        revision: collection.row_type_revision,
        dropped_positions: Vec::new(),
        fields,
    }))
}

#[cfg(test)]
#[path = "user_types/tests.rs"]
mod tests;

//! Shared parsing and rendering for built-in object identity names, and the
//! `reg*` object identifier lookups that resolve names against a catalog.
//!
//! [`ObjectScope`] resolves names to OIDs against the session's database and
//! `search_path`, and renders OIDs back to names, qualifying a name only when
//! the search path would not find the same object, as PostgreSQL does.

pub mod enum_types;
mod names;
mod routines;

use crate::builtin_identity::{
    builtin_identities, BOOTSTRAP_ROLE_OID, INFORMATION_SCHEMA_NAMESPACE_OID,
    PG_CATALOG_NAMESPACE_OID, PG_TOAST_NAMESPACE_OID, PUBLIC_NAMESPACE_OID,
};
use crate::catalog::{
    canonical_identifier_component, canonical_relation_name, canonical_schema_name, local_name,
    Catalog, SchemaId, DEFAULT_SCHEMA,
};
use crate::LookupScope;
use cassie_core::catalog::identifier::{leading_qualified_name, qualified_name, Identifier};
use cassie_core::types::object_id::{parse_oid_text, FIRST_NORMAL_OBJECT_ID};
use cassie_core::types::{ObjectIdKind, ObjectIdentifierError};
pub use names::{builtin_type_oid, quote_identifier, signature, strip_array_dimensions};
pub use routines::{
    operator_label, operator_signature_label, resolve_operator, resolve_operator_signature,
};

#[cfg(test)]
#[path = "object_identity/enum_types_tests.rs"]
mod enum_types_tests;
#[path = "object_identity/identify.rs"]
mod identify;
#[cfg(test)]
mod relation_tests;
#[path = "object_identity/user_routines.rs"]
mod user_routines;
pub use user_routines::RoutineDescription;
#[path = "object_identity/user_types.rs"]
mod user_types;

pub use identify::dropped_column_name;
pub use identify::{ObjectIdentity, UnsupportedObjectClass};

pub use crate::catalog::indexes::catalog_index_oid;
pub use cassie_core::catalog::object_identity::normal_oid;
pub use cassie_core::catalog::object_identity::stable_index_oid;

/// The catalog and name-resolution context a lookup runs in.
pub struct ObjectScope<'a> {
    catalog: &'a Catalog,
    scope: LookupScope<'a>,
    /// Lowercase names of schemas the role has no `USAGE` on; a qualified
    /// `reg*` name in one of them is `42501`, as in PostgreSQL.
    unusable_schemas: std::collections::HashSet<String>,
}

/// A relation's place in the catalog.
struct RelationIdentity {
    oid: u32,
    schema: String,
    name: String,
}

impl<'a> ObjectScope<'a> {
    #[must_use]
    pub fn new(catalog: &'a Catalog, scope: LookupScope<'a>) -> Self {
        Self {
            catalog,
            scope,
            unusable_schemas: std::collections::HashSet::new(),
        }
    }

    /// Makes qualified names in `schemas` fail with `42501`.
    #[must_use]
    pub fn with_unusable_schemas(mut self, schemas: std::collections::HashSet<String>) -> Self {
        self.unusable_schemas = schemas;
        self
    }

    /// `42501` when `text` qualifies a name with a schema the role cannot use.
    fn check_schema_usage(
        &self,
        kind: ObjectIdKind,
        text: &str,
    ) -> Result<(), ObjectIdentifierError> {
        if self.unusable_schemas.is_empty()
            || !matches!(
                kind,
                ObjectIdKind::RegClass
                    | ObjectIdKind::RegType
                    | ObjectIdKind::RegProc
                    | ObjectIdKind::RegProcedure
            )
        {
            return Ok(());
        }
        // White space around a dot is insignificant in a qualified name, so
        // the schema is read by the same rules the resolvers apply.
        let parts = leading_qualified_name(text);
        let Some(schema) = parts
            .len()
            .checked_sub(2)
            .and_then(|index| parts.get(index))
        else {
            return Ok(());
        };
        if self
            .unusable_schemas
            .contains(&schema.value.to_ascii_lowercase())
        {
            return Err(ObjectIdentifierError::PermissionDenied {
                schema: quote_identifier(&schema.value),
            });
        }
        Ok(())
    }

    /// Resolves `reg*` text input. `Ok(None)` means the object does not exist;
    /// malformed input is an error at this resolver boundary. Nullable
    /// `to_reg*` callers apply their documented per-kind error behavior.
    ///
    /// # Errors
    /// Returns PostgreSQL's error for malformed or ambiguous input.
    pub fn resolve(
        &self,
        kind: ObjectIdKind,
        text: &str,
    ) -> Result<Option<u32>, ObjectIdentifierError> {
        let trimmed = text.trim();
        if trimmed == "-" {
            return Ok(Some(0));
        }
        if trimmed
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_digit())
        {
            return parse_oid_text(trimmed).map(Some);
        }
        self.check_schema_usage(kind, trimmed)?;
        match kind {
            ObjectIdKind::Oid => parse_oid_text(trimmed).map(Some),
            ObjectIdKind::RegClass => self.resolve_relation(trimmed),
            ObjectIdKind::RegType => match builtin_type_oid(trimmed)? {
                Some(oid) => Ok(Some(oid)),
                None => self.resolve_user_type(trimmed),
            },
            ObjectIdKind::RegNamespace => self.resolve_namespace_text(trimmed),
            ObjectIdKind::RegRole => self.resolve_role(trimmed),
            ObjectIdKind::RegCollation => Ok(resolve_builtin_name(
                trimmed,
                &builtin_identities().collations,
            )?),
            ObjectIdKind::RegConfig => Ok(resolve_builtin_name(
                trimmed,
                &builtin_identities().text_search_configs,
            )?),
            ObjectIdKind::RegDictionary => Ok(resolve_builtin_name(
                trimmed,
                &builtin_identities().text_search_dictionaries,
            )?),
            ObjectIdKind::RegProc => self.resolve_proc(trimmed),
            ObjectIdKind::RegProcedure => self.resolve_procedure(trimmed),
            ObjectIdKind::RegOper => resolve_operator(trimmed),
            ObjectIdKind::RegOperator => resolve_operator_signature(trimmed),
        }
    }

    /// Resolves input for a cast, where a missing object is an error.
    ///
    /// # Errors
    /// Returns PostgreSQL's error for malformed, ambiguous or missing objects.
    pub fn resolve_required(
        &self,
        kind: ObjectIdKind,
        text: &str,
    ) -> Result<u32, ObjectIdentifierError> {
        self.resolve(kind, text)?
            .ok_or_else(|| ObjectIdentifierError::Undefined {
                kind,
                name: text.trim().to_string(),
            })
    }

    /// Renders `reg*` output for `oid`.
    #[must_use]
    pub fn label(&self, kind: ObjectIdKind, oid: u32) -> String {
        if oid == 0 && kind.is_alias() {
            return "-".to_string();
        }
        let label = match kind {
            ObjectIdKind::Oid => None,
            ObjectIdKind::RegClass => self.relation_label(oid),
            ObjectIdKind::RegType => builtin_identities()
                .type_by_oid(oid)
                .map(|row| row.display.clone())
                .or_else(|| self.user_type_label(oid)),
            ObjectIdKind::RegNamespace => {
                self.namespace_name(oid).map(|name| quote_identifier(&name))
            }
            ObjectIdKind::RegRole => self.role_name(oid).map(|name| quote_identifier(&name)),
            ObjectIdKind::RegCollation => builtin_label(oid, &builtin_identities().collations),
            ObjectIdKind::RegConfig => {
                builtin_label(oid, &builtin_identities().text_search_configs)
            }
            ObjectIdKind::RegDictionary => {
                builtin_label(oid, &builtin_identities().text_search_dictionaries)
            }
            ObjectIdKind::RegProc => self.proc_label(oid),
            ObjectIdKind::RegProcedure => self.procedure_label(oid),
            ObjectIdKind::RegOper => operator_label(oid),
            ObjectIdKind::RegOperator => operator_signature_label(oid),
        };
        label.unwrap_or_else(|| oid.to_string())
    }

    fn resolve_relation(&self, text: &str) -> Result<Option<u32>, ObjectIdentifierError> {
        let parts = qualified_name(text)?;
        let (schema, name) = match parts.as_slice() {
            [name] => (None, name),
            [schema, name] => (Some(schema), name),
            [database, schema, name] => {
                if !database.value.eq_ignore_ascii_case(self.scope.database) {
                    return Err(ObjectIdentifierError::CrossDatabase(text.to_string()));
                }
                (Some(schema), name)
            }
            _ => {
                return Err(ObjectIdentifierError::ImproperQualifiedName(
                    text.to_string(),
                ))
            }
        };
        let found = match schema {
            None => self
                .scope
                .relation_search_iter()
                .find_map(|schema| self.relation_in_schema(schema, &name.value)),
            Some(schema) => {
                self.relation_in_schema(self.scope.named_schema(&schema.value), &name.value)
            }
        };
        Ok(found
            .filter(|relation| self.matches_quoted_relation(relation.oid, schema, name))
            .map(|relation| relation.oid))
    }

    /// Whether the relation `oid` is spelled exactly as the quoted parts of a
    /// name. Unquoted input is folded and matched without regard to case,
    /// because unquoted DDL keeps the case a relation or schema was written in.
    fn matches_quoted_relation(
        &self,
        oid: u32,
        schema: Option<&Identifier>,
        name: &Identifier,
    ) -> bool {
        if !name.quoted && !schema.is_some_and(|schema| schema.quoted) {
            return true;
        }
        let Some(stored) = self.relation_by_oid(oid) else {
            return true;
        };
        (!name.quoted || stored.name == name.value)
            && schema.is_none_or(|schema| !schema.quoted || stored.schema == schema.value)
    }

    fn relation_in_schema(&self, schema: &str, name: &str) -> Option<RelationIdentity> {
        if crate::catalog::is_system_schema(schema) {
            let schema = schema.to_ascii_lowercase();
            return builtin_identities()
                .relations
                .iter()
                .find(|relation| relation.namespace == schema && relation.name == name)
                .map(|relation| RelationIdentity {
                    oid: relation.oid,
                    schema: relation.namespace.clone(),
                    name: relation.name.clone(),
                });
        }
        let canonical = canonical_relation_name(self.scope.database, schema, name);
        let stored = stored_relation_oid(self.catalog, &canonical).or_else(|| {
            // An instance without a database catalog stores relations under
            // their unscoped names, whatever the session's binding scope.
            // With databases registered, a bare name could match a relation
            // in another database, so that fallback stays disabled.
            if !self.catalog.database_map_is_empty() {
                return None;
            }
            let unscoped = Self::unscoped_relation_name(&canonical, schema, name);
            stored_relation_oid(self.catalog, &unscoped)
        });
        if let Some(oid) = stored {
            return Some(RelationIdentity {
                oid,
                schema: schema.to_string(),
                name: name.to_string(),
            });
        }
        self.index_in_schema(schema, name)
            .or_else(|| self.composite_relation_in_schema(schema, name))
    }

    /// The `relkind = 'c'` `pg_class` row a composite type owns.
    fn composite_relation_in_schema(&self, schema: &str, name: &str) -> Option<RelationIdentity> {
        let metadata = self.catalog.get_composite_type(&canonical_relation_name(
            self.scope.database,
            schema,
            name,
        ))?;
        Some(RelationIdentity {
            oid: metadata.relation_oid(),
            schema: metadata.schema_name(),
            name: metadata.local_name(),
        })
    }

    /// The name a table, view or sequence is stored under: the database
    /// canonical name, or the unscoped name of an instance without databases.
    fn stored_relation_name(&self, schema: &str, name: &str) -> String {
        let canonical = canonical_relation_name(self.scope.database, schema, name);
        let exists = |stored: &str| {
            self.catalog.get_collection(stored).is_some()
                || self.catalog.get_view(stored).is_some()
                || self.catalog.get_sequence(stored).is_some()
        };
        if exists(&canonical) || !self.catalog.database_map_is_empty() {
            return canonical;
        }
        let unscoped = Self::unscoped_relation_name(&canonical, schema, name);
        if exists(&unscoped) {
            unscoped
        } else {
            canonical
        }
    }

    /// The name an unscoped catalog stores a relation under: bare for
    /// `public`, `schema.name` elsewhere, and database-qualified when a
    /// component needs escaping.
    fn unscoped_relation_name(canonical: &str, schema: &str, name: &str) -> String {
        let escaped = |component: &str| canonical_identifier_component(component) != component;
        if escaped(schema) || escaped(name) {
            canonical.to_string()
        } else if schema.eq_ignore_ascii_case(DEFAULT_SCHEMA) {
            name.to_string()
        } else {
            canonical_schema_name(schema, name)
        }
    }

    fn index_in_schema(&self, schema: &str, name: &str) -> Option<RelationIdentity> {
        self.catalog
            .logical_indexes_snapshot()
            .into_iter()
            .find_map(|index| {
                if !self
                    .catalog
                    .is_published_in_postgresql_catalogs(&index, Some(self.scope.database))
                {
                    return None;
                }
                let (index_schema, _) = self.stored_relation_parts(&index.collection)?;
                if !index_schema.eq_ignore_ascii_case(schema)
                    || !local_name(&index.name).eq_ignore_ascii_case(name)
                {
                    return None;
                }
                Some(RelationIdentity {
                    oid: catalog_index_oid(&index),
                    schema: index_schema,
                    name: local_name(&index.name),
                })
            })
    }

    /// The schema and relation name of a stored relation name that belongs to
    /// the session database. Names scoped to another database yield `None`; an
    /// instance without databases stores unscoped `schema.name` or bare names.
    fn stored_relation_parts(&self, stored: &str) -> Option<(String, String)> {
        crate::user_types::stored_relation_parts(self.catalog, self.scope.database, stored)
    }

    fn relation_by_oid(&self, oid: u32) -> Option<RelationIdentity> {
        if oid < FIRST_NORMAL_OBJECT_ID {
            return builtin_identities()
                .relations
                .iter()
                .find(|relation| relation.oid == oid)
                .map(|relation| RelationIdentity {
                    oid,
                    schema: relation.namespace.clone(),
                    name: relation.name.clone(),
                });
        }
        let id = u64::from(oid - FIRST_NORMAL_OBJECT_ID);
        if let Some(metadata) = self
            .catalog
            .list_composite_types_for_database(self.scope.database)
            .into_iter()
            .find(|metadata| metadata.relation_oid() == oid)
        {
            return Some(RelationIdentity {
                oid,
                schema: metadata.schema_name(),
                name: metadata.local_name(),
            });
        }
        if let Some(index) = self
            .catalog
            .logical_indexes_snapshot()
            .into_iter()
            .find(|index| {
                self.catalog
                    .is_published_in_postgresql_catalogs(index, Some(self.scope.database))
                    && catalog_index_oid(index) == oid
                    && self.stored_relation_parts(&index.collection).is_some()
            })
        {
            let (schema, _) = self.stored_relation_parts(&index.collection)?;
            return Some(RelationIdentity {
                oid,
                schema,
                name: local_name(&index.name),
            });
        }
        let name = self
            .catalog
            .collection_name_by_storage_id(id)
            .or_else(|| {
                self.catalog
                    .list_views()
                    .into_iter()
                    .find(|view| view.object_id == id)
                    .map(|view| view.name)
            })
            .or_else(|| {
                self.catalog
                    .list_sequences()
                    .into_iter()
                    .find(|sequence| sequence.object_id == id)
                    .map(|sequence| sequence.name)
            })
            .or_else(|| {
                self.catalog
                    .list_projection_metadata()
                    .into_iter()
                    .find(|projection| {
                        projection.kind == crate::catalog::ProjectionKind::Materialized
                            && projection
                                .materialized
                                .as_ref()
                                .is_some_and(crate::catalog::is_sql_materialized_view)
                            && stable_materialized_view_oid(projection.projection_id()) == oid
                    })
                    .map(|projection| projection.collection)
            })?;
        let (schema, name) = self.stored_relation_parts(&name)?;
        Some(RelationIdentity { oid, schema, name })
    }

    /// The canonical catalog name of the user relation with `oid`.
    #[must_use]
    pub fn relation_canonical_name(&self, oid: u32) -> Option<String> {
        let relation = self.relation_by_oid(oid)?;
        Some(canonical_relation_name(
            self.scope.database,
            &relation.schema,
            &relation.name,
        ))
    }

    /// Whether the relation's bare name finds it on the search path. `None` for
    /// an unknown `oid`.
    #[must_use]
    pub fn relation_is_visible(&self, oid: u32) -> Option<bool> {
        let relation = self.relation_by_oid(oid)?;
        Some(self.is_visible(&relation))
    }

    fn is_visible(&self, relation: &RelationIdentity) -> bool {
        self.scope
            .relation_search_iter()
            .find_map(|schema| self.relation_in_schema(schema, &relation.name))
            .is_some_and(|found| found.oid == relation.oid)
    }

    /// Whether the bare `name` finds the relation of that name in `schema`.
    #[must_use]
    pub fn finds_bare_relation(&self, schema: &str, name: &str) -> bool {
        self.scope
            .relation_search_iter()
            .find_map(|schema| self.relation_in_schema(schema, name))
            .is_some_and(|found| found.schema.eq_ignore_ascii_case(schema))
    }

    fn relation_label(&self, oid: u32) -> Option<String> {
        let relation = self.relation_by_oid(oid)?;
        Some(if self.is_visible(&relation) {
            quote_identifier(&relation.name)
        } else {
            format!(
                "{}.{}",
                quote_identifier(&relation.schema),
                quote_identifier(&relation.name)
            )
        })
    }

    fn resolve_namespace_text(&self, text: &str) -> Result<Option<u32>, ObjectIdentifierError> {
        let parts = qualified_name(text)?;
        let [name] = parts.as_slice() else {
            return Err(ObjectIdentifierError::InvalidName(text.to_string()));
        };
        // A quoted schema name is exact; unquoted DDL keeps the written case,
        // so an unquoted name matches without regard to case.
        Ok(self.namespace_oid(&name.value).filter(|oid| {
            !name.quoted
                || self
                    .namespace_name(*oid)
                    .is_none_or(|stored| stored == name.value)
        }))
    }

    /// The OID of schema `name` in the current database.
    #[must_use]
    pub fn namespace_oid(&self, name: &str) -> Option<u32> {
        match name {
            "pg_catalog" => Some(PG_CATALOG_NAMESPACE_OID),
            "pg_toast" => Some(PG_TOAST_NAMESPACE_OID),
            "information_schema" => Some(INFORMATION_SCHEMA_NAMESPACE_OID),
            _ if name.eq_ignore_ascii_case(DEFAULT_SCHEMA) => Some(PUBLIC_NAMESPACE_OID),
            _ => stored_namespace_oid(
                self.catalog,
                &canonical_schema_name(self.scope.database, name),
            ),
        }
    }

    /// The OID of the schema that is stored as `name`, for a text argument that
    /// names it as it is and is not parsed as an identifier.
    #[must_use]
    pub fn exact_namespace_oid(&self, name: &str) -> Option<u32> {
        self.namespace_oid(name).filter(|oid| {
            self.namespace_name(*oid)
                .is_none_or(|stored| stored == name)
        })
    }

    fn namespace_name(&self, oid: u32) -> Option<String> {
        match oid {
            PG_CATALOG_NAMESPACE_OID => Some("pg_catalog".to_string()),
            PG_TOAST_NAMESPACE_OID => Some("pg_toast".to_string()),
            INFORMATION_SCHEMA_NAMESPACE_OID => Some("information_schema".to_string()),
            PUBLIC_NAMESPACE_OID => Some(DEFAULT_SCHEMA.to_string()),
            oid if oid >= FIRST_NORMAL_OBJECT_ID => {
                let id = u64::from(oid - FIRST_NORMAL_OBJECT_ID);
                let namespace = self
                    .catalog
                    .list_namespaces()
                    .into_iter()
                    .find(|namespace| namespace.object_id == id)?;
                // The stored name is canonical: a component holding a quote,
                // dot or space is quoted and escaped there, so it is parsed
                // back to the plain schema name before `quote_ident` output.
                let stored = SchemaId::parse_canonical(&namespace.name)?;
                stored
                    .database
                    .eq_ignore_ascii_case(self.scope.database)
                    .then_some(stored.schema)
            }
            _ => None,
        }
    }

    fn resolve_role(&self, text: &str) -> Result<Option<u32>, ObjectIdentifierError> {
        let parts = qualified_name(text)?;
        let [name] = parts.as_slice() else {
            return Err(ObjectIdentifierError::InvalidName(text.to_string()));
        };
        Ok(self.role_oid(&name.value))
    }

    /// The OID of role `name`; the bootstrap administrator is OID 10.
    #[must_use]
    pub fn role_oid(&self, name: &str) -> Option<u32> {
        let role = self.catalog.get_role(name)?;
        catalog_role_oid(&role)
    }

    #[must_use]
    pub fn role_name(&self, oid: u32) -> Option<String> {
        self.catalog
            .list_roles()
            .into_iter()
            .find(|role| catalog_role_oid(role) == Some(oid))
            .map(|role| role.name)
    }
}

#[must_use]
pub fn catalog_role_oid(role: &crate::catalog::RoleMeta) -> Option<u32> {
    if role.is_admin && role.object_id == 0 {
        Some(BOOTSTRAP_ROLE_OID)
    } else {
        normal_oid(role.object_id)
    }
}

/// The OID of a user table, view or sequence by canonical name.
#[must_use]
pub fn stored_relation_oid(catalog: &Catalog, canonical: &str) -> Option<u32> {
    if let Some(collection) = catalog.get_collection(canonical) {
        normal_oid(collection.storage_id)
    } else if let Some(view) = catalog.get_view(canonical) {
        normal_oid(view.object_id)
    } else if let Some(projection) =
        catalog
            .get_materialized_projection(canonical)
            .filter(|projection| {
                projection
                    .materialized
                    .as_ref()
                    .is_some_and(crate::catalog::is_sql_materialized_view)
            })
    {
        Some(stable_materialized_view_oid(projection.projection_id()))
    } else {
        normal_oid(catalog.get_sequence(canonical)?.object_id)
    }
}

/// Stable catalog OID for a SQL materialized view, keyed by its persisted
/// projection identity so refresh and same-schema rename keep the relation OID.
#[must_use]
fn stable_materialized_view_oid(projection_id: &str) -> u32 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in "materialized-view:".bytes().chain(projection_id.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let oid_range = u64::from(u32::MAX - 0x8000_0000);
    u32::try_from(hash % oid_range).unwrap_or(0) | 0x8000_0000
}

/// The OID of a schema by canonical name, including the fixed system schemas.
#[must_use]
pub fn stored_namespace_oid(catalog: &Catalog, canonical: &str) -> Option<u32> {
    let local = crate::catalog::SchemaId::parse_canonical(canonical)
        .map_or_else(|| canonical.to_string(), |schema| schema.schema);
    match local.as_str() {
        "pg_catalog" => Some(PG_CATALOG_NAMESPACE_OID),
        "pg_toast" => Some(PG_TOAST_NAMESPACE_OID),
        "information_schema" => Some(INFORMATION_SCHEMA_NAMESPACE_OID),
        _ if local.eq_ignore_ascii_case(DEFAULT_SCHEMA) => Some(PUBLIC_NAMESPACE_OID),
        _ => normal_oid(catalog.get_namespace(canonical)?.object_id),
    }
}

/// Resolve a SQL type OID using the active database for database-owned types.
#[must_use]
pub fn type_oid_for_database(
    catalog: &crate::catalog::Catalog,
    database: &str,
    data_type: &cassie_core::types::DataType,
) -> Option<i64> {
    match data_type {
        cassie_core::types::DataType::Vector(_) => catalog
            .get_extension(database, "vector")?
            .vector_type_object_id
            .and_then(normal_oid)
            .map(i64::from),
        _ => enum_types::enum_column_type_oid(data_type).or_else(|| Some(data_type.type_oid())),
    }
}

fn resolve_builtin_name(
    text: &str,
    rows: &[crate::builtin_identity::BuiltinNamedRow],
) -> Result<Option<u32>, ObjectIdentifierError> {
    let parts = qualified_name(text)?;
    let name = match parts.as_slice() {
        [name] => name,
        [Identifier { value, .. }, name] if value == "pg_catalog" => name,
        [_, _] => return Ok(None),
        _ => return Err(ObjectIdentifierError::InvalidName(text.to_string())),
    };
    Ok(rows
        .iter()
        .find(|row| row.name == name.value)
        .map(|row| row.oid))
}

fn builtin_label(oid: u32, rows: &[crate::builtin_identity::BuiltinNamedRow]) -> Option<String> {
    rows.iter()
        .find(|row| row.oid == oid)
        .map(|row| quote_identifier(&row.name))
}

#[cfg(test)]
#[path = "object_identity/index_tests.rs"]
mod tests;

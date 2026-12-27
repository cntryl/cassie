//! Catalog schemas, type and object lookup, and snapshot metadata accounting.
//! Each catalog view owns its revisions and cached derived metadata.

pub mod builtin_identity;
pub mod catalog;
pub mod object_identity;
mod revisions;
mod schemas;
pub mod snapshot;
pub mod state;
pub mod subquery_outcome;
pub mod user_types;
pub mod virtual_views;
pub use revisions::CatalogRevisions;
pub use schemas::{virtual_view_schema, CollectionSchema, FieldMeta};
#[cfg(test)]
mod schema_tests;

use cassie_core::catalog::scope::{is_temporary_schema, DEFAULT_SCHEMA, PG_CATALOG_SCHEMA};

/// Borrowed database and schema lookup scope for resolving catalog names.
#[derive(Debug, Clone, Copy)]
pub struct LookupScope<'a> {
    /// Database against which names are resolved.
    pub database: &'a str,
    /// Explicit schema search path, in caller-supplied order.
    pub search_path: &'a [String],
    /// Whether database qualification must match `database`.
    pub enforce_database_scope: bool,
}

impl<'a> LookupScope<'a> {
    /// The visible schema reported as current.
    #[must_use]
    pub fn current_schema(self) -> &'a str {
        self.search_path
            .iter()
            .find(|schema| !is_temporary_schema(schema))
            .map_or(DEFAULT_SCHEMA, String::as_str)
    }

    /// The schema that a written one denotes: `pg_temp` is the one of the session.
    #[must_use]
    pub fn named_schema<'n>(self, schema: &'n str) -> &'n str
    where
        'a: 'n,
    {
        if schema != "pg_temp" {
            return schema;
        }
        let mut path = self.search_path.iter();
        path.find(|entry| is_temporary_schema(entry))
            .map_or(schema, String::as_str)
    }

    /// Search order with implicit `pg_catalog` precedence.
    #[must_use]
    pub fn relation_search_order(self) -> Vec<&'a str> {
        self.relation_search_iter().collect()
    }

    fn relation_search_iter(self) -> impl Iterator<Item = &'a str> {
        // Temporary tables hide even the relations of `pg_catalog`.
        let temporary = self
            .search_path
            .first()
            .filter(|schema| is_temporary_schema(schema));
        let explicit = self
            .search_path
            .iter()
            .any(|schema| schema.eq_ignore_ascii_case(PG_CATALOG_SCHEMA));
        let written = &self.search_path[usize::from(temporary.is_some())..];
        temporary
            .into_iter()
            .map(String::as_str)
            .chain((!explicit).then_some(PG_CATALOG_SCHEMA))
            .chain(written.iter().map(String::as_str))
    }
}

#[must_use]
pub fn normalize_search_path(path: Vec<String>) -> Vec<String> {
    let mut normalized = path
        .into_iter()
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>();
    if normalized.is_empty() {
        normalized.push(DEFAULT_SCHEMA.to_string());
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::LookupScope;

    #[test]
    fn should_preserve_search_order_with_repeated_catalog_entries() {
        // Arrange
        let path = ["app", "PG_Catalog", "app", "pg_catalog"].map(str::to_owned);
        let scope = LookupScope {
            database: "db",
            search_path: &path,
            enforce_database_scope: true,
        };
        // Act
        let explicit = scope.relation_search_order();
        let empty = LookupScope {
            search_path: &[],
            ..scope
        };
        let implicit = LookupScope {
            search_path: &path[..1],
            ..scope
        };
        let empty_order = empty.relation_search_order();
        let implicit_order = implicit.relation_search_order();
        // Assert
        assert_eq!(explicit, ["app", "PG_Catalog", "app", "pg_catalog"]);
        assert_eq!(empty_order, ["pg_catalog"]);
        assert_eq!(implicit_order, ["pg_catalog", "app"]);
        assert!(scope.relation_search_iter().eq(explicit));
        assert!(empty.relation_search_iter().eq(empty_order));
        assert!(implicit.relation_search_iter().eq(implicit_order));
    }

    #[test]
    fn should_respect_pg_catalog_search_precedence() {
        // Arrange
        let implicit = vec!["public".to_owned()];
        let explicit = vec!["app".to_owned(), "pg_catalog".to_owned()];
        // Act
        let implicit_order = LookupScope {
            database: "db",
            search_path: &implicit,
            enforce_database_scope: true,
        }
        .relation_search_order();
        let explicit_order = LookupScope {
            database: "db",
            search_path: &explicit,
            enforce_database_scope: true,
        }
        .relation_search_order();
        // Assert
        assert_eq!(implicit_order, ["pg_catalog", "public"]);
        assert_eq!(explicit_order, ["app", "pg_catalog"]);
    }
}

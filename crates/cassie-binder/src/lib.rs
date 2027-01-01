//! SQL name resolution, type selection and session binding inputs.

pub mod aliases;
pub mod ast;
pub mod catalog_scope;
pub mod check_comparison;
pub mod conditional;
pub mod cte_identity;
pub mod definition_guard;
pub mod parser;
pub mod source_identity;

use cassie_catalog::{normalize_search_path, LookupScope};
use cassie_core::catalog::scope::DEFAULT_SCHEMA;

#[derive(Debug, Clone)]
pub struct BindingContext {
    pub database: String,
    pub search_path: Vec<String>,
    pub enforce_database_scope: bool,
    /// The database a stored name without a database part resolves to: the
    /// instance default. `None` when the caller does not know it.
    pub unqualified_database: Option<String>,
    /// The session's temporal view, which resolves a zone-less `timestamptz`
    /// literal written in DDL (a CHECK bound). `None` reads UTC.
    pub temporal: Option<std::sync::Arc<cassie_core::types::extended::temporal::TemporalSession>>,
    /// The stored definitions of an earlier version that are being checked, the
    /// outermost first. Empty outside such a check.
    pub older_definitions: Vec<String>,
    /// The schema of the session's temporary tables, also written as `pg_temp`.
    pub temporary_schema: Option<String>,
    /// Whether the search path names no existing schema, so that an object
    /// without a schema has no place to be created in.
    pub no_schema_selected: bool,
    /// The relations that a stored definition was created with. An unqualified
    /// name means one of these, also when the path finds a newer one first.
    pub definition_relations: Vec<String>,
}

impl Default for BindingContext {
    fn default() -> Self {
        Self::unscoped("postgres", vec![DEFAULT_SCHEMA.to_string()])
    }
}

impl BindingContext {
    #[must_use]
    pub fn new(database: impl Into<String>, search_path: Vec<String>) -> Self {
        Self::scoped(database, search_path)
    }

    #[must_use]
    pub fn scoped(database: impl Into<String>, search_path: Vec<String>) -> Self {
        Self {
            database: database.into(),
            search_path: normalize_search_path(search_path),
            enforce_database_scope: true,
            unqualified_database: None,
            temporal: None,
            older_definitions: Vec::new(),
            temporary_schema: None,
            no_schema_selected: false,
            definition_relations: Vec::new(),
        }
    }

    #[must_use]
    pub fn unscoped(database: impl Into<String>, search_path: Vec<String>) -> Self {
        Self {
            database: database.into(),
            search_path: normalize_search_path(search_path),
            enforce_database_scope: false,
            unqualified_database: None,
            temporal: None,
            older_definitions: Vec::new(),
            temporary_schema: None,
            no_schema_selected: false,
            definition_relations: Vec::new(),
        }
    }

    /// Records the session temporal view that DDL literals resolve under.
    #[must_use]
    pub fn with_temporal_session(
        mut self,
        session: Option<std::sync::Arc<cassie_core::types::extended::temporal::TemporalSession>>,
    ) -> Self {
        self.temporal = session;
        self
    }

    /// Records the schema of the session's temporary tables.
    #[must_use]
    pub fn with_temporary_schema(mut self, schema: Option<&str>) -> Self {
        self.temporary_schema = schema.map(str::to_owned);
        self
    }

    /// Records whether the search path names no existing schema.
    #[must_use]
    pub fn with_no_schema_selected(mut self, no_schema_selected: bool) -> Self {
        self.no_schema_selected = no_schema_selected;
        self
    }

    /// Records the relations that a stored definition was created with.
    #[must_use]
    pub fn with_definition_relations(mut self, relations: &[String]) -> Self {
        self.definition_relations = relations.to_vec();
        self
    }

    /// The context for the body of a function that the stored definition calls. Its names
    /// are the function's own, so the relations of the definition say nothing about them.
    #[must_use]
    pub fn for_function_body(mut self) -> Self {
        self.definition_relations.clear();
        self
    }

    /// Whether the unqualified `name` can mean `relation` in this context. The recorded
    /// relations leave out system relations, which no later table can hide.
    #[must_use]
    pub fn admits_relation(&self, name: &str, relation: &str) -> bool {
        if matches!(
            cassie_core::catalog::scope::parse_name(relation),
            Ok(cassie_core::catalog::scope::ParsedName::SchemaQualified { schema, .. })
                if cassie_core::catalog::scope::is_system_schema(&schema)
        ) {
            return true;
        }
        let mut known = self
            .definition_relations
            .iter()
            .filter(|known| cassie_core::catalog::scope::local_name(known) == name)
            .peekable();
        known.peek().is_none() || known.any(|known| known == relation)
    }

    /// Records the instance default database, which bare stored names use.
    #[must_use]
    pub fn with_unqualified_database(mut self, database: impl Into<String>) -> Self {
        self.unqualified_database = Some(database.into());
        self
    }

    /// Whether an owned sequence of `bound_table` may keep its legacy bare
    /// name. A bare name is stored in the instance default database, so it is
    /// only correct for a table in that database; a table in any other database
    /// needs a sequence name qualified with its own database.
    #[must_use]
    pub fn keeps_bare_sequence_name(&self, bound_table: &str) -> bool {
        match (
            self.unqualified_database.as_deref(),
            cassie_core::catalog::scope::relation_database_name(bound_table),
        ) {
            (Some(default), Some(database)) => default.eq_ignore_ascii_case(&database),
            _ => true,
        }
    }

    #[must_use]
    pub fn lookup_scope(&self) -> LookupScope<'_> {
        LookupScope {
            database: &self.database,
            search_path: &self.search_path,
            enforce_database_scope: self.enforce_database_scope,
        }
    }

    #[must_use]
    pub fn current_schema(&self) -> &str {
        self.lookup_scope().current_schema()
    }

    /// The schema that a new object without a schema goes to, or `None` when
    /// the search path names no existing schema.
    #[must_use]
    pub fn creation_schema(&self) -> Option<&str> {
        (!self.no_schema_selected).then(|| self.current_schema())
    }

    #[must_use]
    pub fn relation_search_order(&self) -> Vec<&str> {
        self.lookup_scope().relation_search_order()
    }

    #[must_use]
    pub const fn scopes_database_objects(&self) -> bool {
        self.enforce_database_scope
    }
}

#[cfg(test)]
mod tests {
    use super::BindingContext;

    #[test]
    fn should_bind_an_empty_search_path_in_the_default_schema() {
        // Arrange
        let path = vec![" ".to_owned()];

        // Act
        let context = BindingContext::scoped("db", path);

        // Assert
        assert_eq!(context.current_schema(), "public");
        assert_eq!(context.relation_search_order(), ["pg_catalog", "public"]);
        assert!(context.lookup_scope().enforce_database_scope);
    }
}

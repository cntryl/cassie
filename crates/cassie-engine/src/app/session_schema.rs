use super::{CassieSession, Catalog};
use crate::sql::binder::existing_schemas;

#[path = "session_schema/object_identifier.rs"]
mod object_identifier;
mod owned_context;
pub(super) use owned_context::OwnedSessionSchemaContext;

#[derive(Clone)]
pub(super) struct SessionSchemaContext {
    catalog: Catalog,
    write_catalog: Catalog,
    publication_catalog: Catalog,
    owner: Option<std::sync::Arc<crate::catalog::ControlledCatalogSnapshot>>,
    default_database: String,
    /// Weak so a session that outlives its `Cassie` does not keep the
    /// storage (and its writer lease) open.
    midge: std::sync::Weak<cassie_storage::adapter::Midge>,
}

impl std::fmt::Debug for SessionSchemaContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionSchemaContext")
            .field("default_database", &self.default_database)
            .finish_non_exhaustive()
    }
}

/// The schemas in which the names of a session resolve. A path that names no
/// existing schema still finds temporary tables and `pg_catalog`.
pub(crate) fn resolved_search_path(
    catalog: &Catalog,
    database: &str,
    session: &CassieSession,
) -> Vec<String> {
    let mut path = selected_schemas(catalog, database, session);
    if path.is_empty() {
        path.push(crate::catalog::PG_CATALOG_SCHEMA.to_owned());
    }
    if let Some(schema) = session.used_temporary_schema() {
        // First, unless the path gives `pg_temp` another place.
        let written = session.search_path();
        let place = written.iter().position(|entry| entry == "pg_temp");
        let place = place.map_or(0, |place| {
            own_schemas(catalog, database, session, &written[..place]).len()
        });
        path.insert(place, schema.to_owned());
    }
    path
}

/// The existing schemas that the search path of a session names.
pub(crate) fn selected_schemas(
    catalog: &Catalog,
    database: &str,
    session: &CassieSession,
) -> Vec<String> {
    own_schemas(catalog, database, session, &session.search_path())
}

/// The existing schemas that `entries` name, without the temporary schemas of
/// other sessions, whose tables no name may reach.
fn own_schemas(
    catalog: &Catalog,
    database: &str,
    session: &CassieSession,
    entries: &[String],
) -> Vec<String> {
    let mut path = existing_schemas(catalog, database, &session.user, entries);
    path.retain(|schema| {
        !crate::catalog::is_temporary_schema(schema)
            || session.temporary_schema() == Some(schema.as_str())
    });
    path
}

impl CassieSession {
    /// Attaches the catalog and storage that session-evaluated functions such
    /// as `nextval` act on.
    pub(crate) fn attach_schema_context(
        &self,
        app: &super::Cassie,
    ) -> Result<(), cassie_runtime::CassieError> {
        self.attach_temporary_schema(app);
        self.with_schema_attachment_guard(|| self.schema_context.replace_from(app))
    }

    /// Used only while a fresh session is constructed, before it is shared.
    pub(crate) fn attach_initial_schema_context(&mut self, app: &super::Cassie) {
        self.attach_temporary_schema(app);
        self.schema_context = std::sync::Arc::new(OwnedSessionSchemaContext::initial(app));
    }

    /// A transaction's private read aliases must not keep its catalog lease
    /// alive after the transaction has retired.
    pub(crate) fn retire_schema_context(&self) {
        if let Some(scope) = self.schema_context.lock().as_mut() {
            scope.catalog = scope.publication_catalog.clone();
            scope.write_catalog = scope.publication_catalog.clone();
            scope.owner = None;
        }
    }

    pub(crate) fn publication_catalog(&self) -> Option<Catalog> {
        self.schema_context
            .lock()
            .as_ref()
            .map(|scope| scope.publication_catalog.clone())
    }

    /// The published catalog, with the storage behind it.
    pub(crate) fn publication(
        &self,
    ) -> Option<(Catalog, std::sync::Arc<cassie_storage::adapter::Midge>)> {
        let context = self.schema_context.lock();
        let scope = context.as_ref()?;
        Some((scope.publication_catalog.clone(), scope.midge.upgrade()?))
    }

    pub(crate) fn publish_sequence_metadata(&self, metadata: &crate::catalog::SequenceMeta) {
        let publication_catalog = self
            .schema_context
            .lock()
            .as_ref()
            .map(|scope| scope.publication_catalog.clone());
        if let Some(publication_catalog) = publication_catalog {
            publication_catalog.update_sequence_cursor(metadata);
            self.mirror_published_sequence_cursor(metadata);
        }
    }

    /// The catalog, binding context and storage for session sequence functions.
    pub(crate) fn sequence_context(
        &self,
    ) -> Option<(
        Catalog,
        cassie_binder::BindingContext,
        std::sync::Arc<cassie_storage::adapter::Midge>,
    )> {
        let midge = self.schema_context.lock().as_ref()?.midge.upgrade()?;
        let (catalog, context) = self.object_lookup_context()?;
        Some((catalog, context, midge))
    }

    /// The catalog and binding context `reg*` lookups resolve names in.
    pub(crate) fn object_lookup_context(&self) -> Option<(Catalog, cassie_binder::BindingContext)> {
        // Read the transaction's overlay before taking the schema context:
        // transaction retirement holds the transaction mutex while it retires
        // the schema context, so the order is always transaction, then context.
        let overlay = self.transaction_catalog_overlay();
        let context = self.schema_context.lock();
        let scope = context.as_ref()?;
        let database = self
            .current_database()
            .unwrap_or(&scope.default_database)
            .to_string();
        let catalog = overlay.unwrap_or_else(|| scope.catalog.clone());
        let search_path = resolved_search_path(&catalog, &database, self);
        Some((
            catalog,
            cassie_binder::BindingContext::scoped(database, search_path),
        ))
    }

    pub(crate) fn current_existing_schema(&self) -> Option<String> {
        let context = self.schema_context.lock();
        context.as_ref().map_or_else(
            || {
                self.search_path()
                    .into_iter()
                    .find(|schema| schema != super::USER_SEARCH_PATH_ENTRY)
            },
            |scope| {
                selected_schemas(
                    &scope.catalog,
                    self.current_database().unwrap_or(&scope.default_database),
                    self,
                )
                .into_iter()
                .next()
            },
        )
    }
}

#[cfg(test)]
mod tests;

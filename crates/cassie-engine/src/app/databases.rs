use super::Cassie;
use crate::catalog::{canonical_schema_name, DatabaseMeta, DEFAULT_SCHEMA};
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use cassie_storage::adapter::DatabaseCreateOutcome;

#[cfg(test)]
mod tests;

impl Cassie {
    #[doc(hidden)]
    pub fn create_logical_database(
        &self,
        name: &str,
        if_not_exists: bool,
    ) -> Result<DatabaseMeta, CassieError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CassieError::InvalidQuery(
                "database name cannot be empty".to_string(),
            ));
        }

        let (database, created) = match self.midge.create_database_with_owner(name, None)? {
            DatabaseCreateOutcome::Created(database) => (database, true),
            DatabaseCreateOutcome::Existing(database) if if_not_exists => (database, false),
            DatabaseCreateOutcome::Existing(database) => {
                return Err(CassieError::CatalogObjectAlreadyExists {
                    kind: CatalogObjectKind::Database,
                    name: database.name,
                });
            }
        };

        let public_schema = canonical_schema_name(&database.name, DEFAULT_SCHEMA);
        let public_namespace = self
            .midge
            .with_database_owner(&database, || self.midge.create_namespace(&public_schema))??;
        #[cfg(test)]
        tests::pause_create_at(tests::CreatePhase::PublicNamespacePrepared);
        let registered = self.midge.with_database_owner(&database, || {
            let ready = self.catalog.get_database(&database.name).as_ref() == Some(&database)
                && self
                    .catalog
                    .get_namespace(&public_schema)
                    .is_some_and(|namespace| namespace.object_id == public_namespace.object_id);
            if !ready {
                self.catalog.register_database_metadata(database.clone());
                self.catalog.register_namespace_meta(public_namespace);
            }
            !ready
        })?;
        if registered {
            self.bump_schema_epoch_and_invalidate_query_cache()?;
        }
        #[cfg(test)]
        tests::pause_create_at(tests::CreatePhase::DatabaseRegistered);
        let graph_created = self.midge.with_database_owner(&database, || {
            if !created
                && self.catalog.graph_schema_state(&database.name)
                    == crate::catalog::graph_schema::GraphSchemaState::UserOwned
            {
                return Ok(false);
            }
            self.ensure_graph_schema_metadata(&database.name)
        })??;
        if graph_created {
            self.bump_schema_epoch_and_invalidate_query_cache()?;
        }

        Ok(database)
    }
}

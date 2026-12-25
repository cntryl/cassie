//! Prepare the restored database's catalog against its unpublished native family.

use super::{DatabaseMeta, Midge, StagedDatabaseFamily};
use crate::adapter::database_catalog_rewrite::{
    key_family, rewrite_catalog_value, rewrite_index_catalog_entry, rewrite_key_component,
    rewrite_string_list, validate_database_catalog_entry,
};
use crate::adapter::vector_indexes::retry_bulk_write_stall;
use crate::adapter::{key_encoding, CassieError, IndexMeta, RawStorageEntry, TransactionMode};
use crate::catalog::graph_schema::graph_schema_namespace;

mod catalog;
mod object_ids;
pub use catalog::{RestoredCollection, RestoredDatabaseCatalog};

impl Midge {
    /// Rewrite the image's catalog and load the target's detached metadata.
    ///
    /// # Errors
    /// Returns an error when staged metadata cannot be rewritten or validated.
    #[doc(hidden)]
    pub fn prepare_staged_database_restore(
        &self,
        staged: &StagedDatabaseFamily,
        source: &str,
        entries: &[RawStorageEntry],
    ) -> Result<RestoredDatabaseCatalog, CassieError> {
        retry_bulk_write_stall(|| self.write_restored_catalog(staged, source, entries))?;
        let tx = self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadOnly)?;
        let mut catalog = Self::load_restored_catalog(&tx, &staged.metadata)?;
        catalog.imported_frontier = catalog.object_id_frontier(&tx)?;
        let graph_schema = graph_schema_namespace(&staged.metadata.name);
        if !catalog
            .namespaces
            .iter()
            .any(|namespace| namespace.name == graph_schema)
        {
            catalog.graph_namespace_to_stage = Some(graph_schema);
        }
        Ok(catalog)
    }

    fn write_restored_catalog(
        &self,
        staged: &StagedDatabaseFamily,
        source: &str,
        entries: &[RawStorageEntry],
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadWrite)?;
        let target = &staged.metadata.name;
        for (key, value) in entries {
            validate_database_catalog_entry(key, value, source)?;
            let family = key_family(key).ok_or_else(|| {
                CassieError::Parse("database image contains an invalid catalog key".to_owned())
            })?;
            let (key, value) = match family {
                "layout" | "database-lifecycle" | "schema-epoch" | "databases" | "database" => {
                    continue;
                }
                "collections" | "namespaces" => {
                    let values = rewrite_string_list(value, source, target)?;
                    let value = serde_json::to_vec(&values)
                        .map_err(|error| CassieError::Parse(error.to_string()))?;
                    (key.clone(), value)
                }
                "index" | "index-publication" => {
                    rewrite_index_catalog_entry(family, value, source, target)?
                }
                _ => (
                    rewrite_key_component(key, source, target),
                    rewrite_catalog_value(family, value, source, target)?,
                ),
            };
            tx.put(key, value, None).map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// Publish one exact staged catalog and invoke the live installer while its
    /// native family and registry are both protected.
    ///
    /// # Errors
    /// Returns an error if the target became occupied or native publication fails.
    #[doc(hidden)]
    pub fn publish_staged_database_restore(
        &self,
        staged: &StagedDatabaseFamily,
        catalog: RestoredDatabaseCatalog,
        reassigned_indexes: &[IndexMeta],
        install: impl FnOnce(&DatabaseMeta, RestoredDatabaseCatalog),
    ) -> Result<u64, CassieError> {
        if catalog.owner != staged.metadata {
            return Err(super::database_owner_changed(&staged.metadata));
        }
        self.publish_staged_database_family(
            staged,
            |name| format!("restore target database '{name}' already exists"),
            |tx| {
                let mut catalog = catalog;
                self.write_restored_index_oids(staged, reassigned_indexes)?;
                if let Some(graph_schema) = catalog.graph_namespace_to_stage.take() {
                    let (namespace, types) = self.stage_restored_graph_schema(
                        staged,
                        tx,
                        catalog.imported_frontier,
                        graph_schema,
                    )?;
                    catalog.namespaces.push(namespace);
                    catalog.composite_types = types;
                } else {
                    Self::reserve_imported_object_ids(tx, catalog.imported_frontier)?;
                }
                let schema_epoch = Self::advance_schema_epoch_in_tx(tx)?;
                Ok((catalog, schema_epoch))
            },
            |owner, (catalog, schema_epoch)| {
                install(owner, catalog);
                schema_epoch
            },
        )
    }

    fn write_restored_index_oids(
        &self,
        staged: &StagedDatabaseFamily,
        indexes: &[IndexMeta],
    ) -> Result<(), CassieError> {
        if indexes.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadWrite)?;
        for index in indexes {
            let key = key_encoding::index_key(&index.collection, &index.name);
            if tx.get(&key).map_err(CassieError::from)?.is_none() {
                return Err(CassieError::Execution(format!(
                    "restored index '{}' is missing from the staged family",
                    index.name
                )));
            }
            let value =
                serde_json::to_vec(index).map_err(|error| CassieError::Parse(error.to_string()))?;
            tx.put(key, value, None).map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}

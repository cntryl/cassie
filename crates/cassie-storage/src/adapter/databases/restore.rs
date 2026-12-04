//! Prepare the restored database's catalog against its unpublished native family.

use super::{DatabaseMeta, Midge, StagedDatabaseFamily};
use crate::adapter::database_catalog_rewrite::{
    key_family, rewrite_catalog_value, rewrite_key_component, rewrite_string_list,
    validate_database_catalog_entry,
};
use crate::adapter::{CassieError, RawStorageEntry, TransactionMode};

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
        entries: Vec<RawStorageEntry>,
    ) -> Result<RestoredDatabaseCatalog, CassieError> {
        self.write_restored_catalog(staged, source, entries)?;
        let tx = self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadOnly)?;
        let mut catalog = Self::load_restored_catalog(&tx, &staged.metadata)?;
        let frontier = catalog.object_id_frontier(&tx)?;
        drop(tx);
        catalog.imported_frontier = frontier;
        if let Some((namespace, types)) = self.stage_restored_graph_schema(staged, frontier)? {
            catalog.namespaces.push(namespace);
            catalog.composite_types = types;
        }
        Ok(catalog)
    }

    fn write_restored_catalog(
        &self,
        staged: &StagedDatabaseFamily,
        source: &str,
        entries: Vec<RawStorageEntry>,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_raw_adapter_tx(staged.handle.id(), TransactionMode::ReadWrite)?;
        let target = &staged.metadata.name;
        for (key, value) in entries {
            validate_database_catalog_entry(&key, &value, source)?;
            let family = key_family(&key).ok_or_else(|| {
                CassieError::Parse("database image contains an invalid catalog key".to_owned())
            })?;
            let (key, value) = match family {
                "layout" | "database-lifecycle" | "schema-epoch" | "databases" | "database" => {
                    continue;
                }
                "collections" | "namespaces" => {
                    let values = rewrite_string_list(&value, source, target)?;
                    let value = serde_json::to_vec(&values)
                        .map_err(|error| CassieError::Parse(error.to_string()))?;
                    (key, value)
                }
                _ => (
                    rewrite_key_component(&key, source, target),
                    rewrite_catalog_value(family, &value, source, target)?,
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
        install: impl FnOnce(&DatabaseMeta, RestoredDatabaseCatalog),
    ) -> Result<(), CassieError> {
        if catalog.owner != staged.metadata {
            return Err(super::database_owner_changed(&staged.metadata));
        }
        self.publish_staged_database_family(
            staged,
            catalog.imported_frontier,
            |name| format!("restore target database '{name}' already exists"),
            |owner| install(owner, catalog),
        )
    }
}

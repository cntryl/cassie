//! Replaces an index whose stored keys cannot be trusted.
//!
//! An index with an expression or a condition that an earlier version built
//! can hold keys that no query computes, or that depend on the session of each
//! write. `IndexMeta::is_outdated` tells such an index by its version.

use cassie_sql::catalog_declarations::IndexMeta;

use super::{key_encoding, CassieError, Midge, RowDecode, RowSchema};
use crate::adapter::{CatalogObjectKind, DocumentRef};

impl Midge {
    /// Computes the keys of `index` from the stored rows and then publishes its
    /// definition in place of the outdated one with that name.
    ///
    /// The new keys belong to a new storage id, so that nothing reads them
    /// before the definition is published, and an interrupted rebuild leaves
    /// the outdated definition in place.
    ///
    /// # Errors
    ///
    /// Returns a unique violation when two rows have the same key, the error of
    /// a key that cannot be computed, or a storage error. The outdated
    /// definition then stays as it was.
    pub fn replace_outdated_scalar_index(
        &self,
        index: &IndexMeta,
    ) -> Result<IndexMeta, CassieError> {
        let collection = self.canonical_collection_name(&index.collection);
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let outdated = self.get_index(&collection, &index.name)?.ok_or_else(|| {
            CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Index,
                name: index.name.clone(),
            }
        })?;
        let row_schema = self.row_schema(&collection)?;
        let mut current = outdated.clone();
        current.expressions.clone_from(&index.expressions);
        current.predicate.clone_from(&index.predicate);
        current.definition_semantics_version = current.current_definition_version();
        self.require_index_definition_version(current.definition_semantics_version)?;
        self.configure_jsonb_unique_index(&mut current, &row_schema)?;

        let rows = self.scan_rows_for_rebuild(&collection, RowDecode::Full)?;
        if current.unique {
            self.validate_unique_index_rows(&current, &rows)?;
        }
        if current.jsonb_key_version().is_some() {
            self.require_jsonb_index_key_layout()?;
        }
        let (relation_id, _) = Self::scalar_index_storage_ids(&outdated)?;
        let generation = self.allocate_object_id()?;
        current.set_storage_ids(relation_id, generation);
        if current.unique {
            current
                .set_reservation_generation(generation)
                .map_err(CassieError::Parse)?;
        }
        let published = self.publish_index_generation(&current, &rows, &row_schema);
        let unused = if published.is_ok() {
            &outdated
        } else {
            &current
        };
        // Nothing reads these keys. They only take space if they stay.
        if let Err(error) = self.delete_index_generation(unused) {
            tracing::warn!(index = %index.name, %error, "unused index keys were not deleted");
        }
        published.map(|()| current)
    }

    fn publish_index_generation(
        &self,
        index: &IndexMeta,
        rows: &[DocumentRef],
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        self.write_prepared_scalar_index_rows(index, rows, row_schema)?;
        let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
        tx.put(
            Self::index_key(&index.collection, &index.name),
            serde_json::to_vec(index).map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    /// Deletes the entries and unique keys that belong to the ids of `index`.
    fn delete_index_generation(&self, index: &IndexMeta) -> Result<(), CassieError> {
        let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
        let entries = Self::scalar_index_data_prefix(relation_id, index_id);
        self.delete_data_keys_with_prefix_in_batches(&index.collection, &entries)?;
        if index.unique {
            let identity = index
                .reservation_identity_details()
                .map_err(CassieError::Parse)?;
            let reservations =
                key_encoding::unique_index_reservation_prefix_for(&index.collection, identity);
            self.delete_data_keys_with_prefix_in_batches(&index.collection, &reservations)?;
        }
        Ok(())
    }
}

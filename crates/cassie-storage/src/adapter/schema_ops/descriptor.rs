//! Current row encoding descriptors and focused descriptor type updates.

use super::{CassieError, Midge, RowSchema, Schema};
use crate::adapter::CatalogObjectKind;
use cassie_sql::catalog_declarations::IndexMeta;

impl Midge {
    /// Delayed work checks published identity, never an enclosing stale view.
    ///
    /// # Errors
    /// Returns an error when the current row schema cannot be read or decoded.
    pub fn current_row_schema_identity(
        &self,
        collection: &str,
    ) -> Result<Option<u64>, CassieError> {
        self.current_row_schema_identity_in_family(collection, None)
    }

    /// Checks the acknowledged copy's native family before reading current identity.
    /// # Errors
    /// Returns an error when current collection metadata cannot be read.
    #[doc(hidden)]
    pub fn current_row_schema_identity_in_family(
        &self,
        collection: &str,
        expected_family: Option<u32>,
    ) -> Result<Option<u64>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let database = crate::catalog::relation_database_name(&collection)
            .unwrap_or_else(|| self.default_database.clone());
        let family = self.database_family(&database)?.id();
        if expected_family.is_some_and(|expected| expected != family) {
            return Ok(None);
        }
        let tx = self.begin_raw_adapter_tx(family, super::super::TransactionMode::ReadOnly)?;
        if let Some(schema) = Self::load_row_schema_from_tx(&tx, &collection)? {
            return Ok(Some(schema.relation_id));
        }
        Ok(tx
            .get(&Self::collection_schema_key(&collection))
            .map_err(CassieError::from)?
            .map(|_| 0))
    }

    /// The stored schema version of the table with `storage_id`, which the
    /// caller knows as `collection`. `None` when nothing is stored under that
    /// name, or when another table has taken it over (#2011).
    ///
    /// Both records are read in one storage transaction, with the changes that
    /// an active schema transaction staged. A rename moves them together.
    ///
    /// # Errors
    /// Returns an error when either record cannot be read or decoded.
    pub fn relation_schema_version(
        &self,
        collection: &str,
        storage_id: u64,
    ) -> Result<Option<u32>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx =
            self.database_tx_for_collection(&collection, super::super::TransactionMode::ReadOnly)?;
        let is_another_table = Self::load_row_schema_from_tx(&tx, &collection)?
            .is_some_and(|schema| schema.relation_id != 0 && schema.relation_id != storage_id);
        if is_another_table {
            return Ok(None);
        }
        Ok(Self::load_projection_metadata_from_tx(&tx, &collection)?
            .map(|metadata| metadata.schema_version))
    }

    ///
    /// # Errors
    /// Returns an error when the collection has no schema or its descriptor cannot be read.
    pub fn row_schema(&self, collection: &str) -> Result<RowSchema, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let statement_read = self.begin_data_readonly_tx_for(&collection)?;
        // RR keeps current name/encoding descriptors distinct from retained
        // rows. Ordinary RC statement views retain their existing Data metadata.
        let tx =
            if statement_read.uses_current_descriptors() {
                super::super::DataReadTransaction::fresh(self.database_tx_for_collection(
                    &collection,
                    super::super::TransactionMode::ReadOnly,
                )?)
            } else {
                statement_read
            };
        Self::row_schema_from_descriptor_tx(&tx, &collection)
    }

    pub(in crate::adapter) fn row_schema_from_descriptor_tx(
        tx: &crate::adapter::AdapterTransaction,
        collection: &str,
    ) -> Result<RowSchema, CassieError> {
        if let Some(row_schema) = Self::load_row_schema_from_tx(tx, collection)? {
            return Ok(row_schema);
        }
        let raw = tx
            .get(&Self::collection_schema_key(collection))
            .map_err(CassieError::from)?
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_string()))?;
        let schema: Schema = serde_json::from_slice(&raw).map_err(|error| {
            CassieError::Parse(format!("invalid schema for '{collection}': {error}"))
        })?;
        Ok(RowSchema::from_schema(&schema))
    }

    /// Gives `field` another type, and `indexes` the expressions and conditions
    /// that go with it. The table has no rows meanwhile, so no key changes.
    ///
    /// # Errors
    /// Returns an error when type validation, row conversion, or schema publication fails.
    pub fn alter_collection_column_type(
        &self,
        collection: &str,
        field: &str,
        data_type: cassie_core::types::DataType,
        indexes: &[IndexMeta],
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        // An index of the column keys its rows as the new type from here on.
        if cassie_core::types::extended::index_key::was_keyed_as_written(&data_type) {
            self.require_typed_index_key_layout()?;
        } else if cassie_core::types::extended::index_key::is_keyed_by_date(&data_type) {
            self.require_date_index_key_layout()?;
        }
        let write_gate = self.collection_write_gate(&collection);
        let _write_guard = write_gate.lock();
        let mut tx = self.begin_data_rw_tx_for(&collection)?;
        Self::stage_column_type(&mut tx, &collection, field, data_type)?;
        for index in indexes {
            let mut stored = Self::lookup_index_from_tx(&tx, &collection, &index.name)?
                .ok_or_else(|| CassieError::CatalogObjectNotFound {
                    kind: CatalogObjectKind::Index,
                    name: index.name.clone(),
                })?;
            stored.expressions.clone_from(&index.expressions);
            stored.predicate.clone_from(&index.predicate);
            tx.put(
                Self::index_key(&stored.collection, &stored.name),
                serde_json::to_vec(&stored)
                    .map_err(|error| CassieError::Parse(error.to_string()))?,
                None,
            )
            .map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// Stages the schema, row-schema and projection-version writes of a
    /// column retype in `tx` without committing, so several can share one
    /// transaction. The caller holds the collection write gate.
    pub(crate) fn stage_column_type(
        tx: &mut super::super::AdapterTransaction,
        collection: &str,
        field: &str,
        data_type: cassie_core::types::DataType,
    ) -> Result<(), CassieError> {
        let collection = collection.to_owned();
        let schema_key = Self::collection_schema_key(&collection);
        let raw = tx
            .get(&schema_key)
            .map_err(CassieError::from)?
            .ok_or_else(|| CassieError::CollectionNotFound(collection.clone()))?;
        let mut schema: Schema = serde_json::from_slice(&raw).map_err(|error| {
            CassieError::Parse(format!("invalid schema for '{collection}': {error}"))
        })?;
        // `field` is the exact column name, so case twins stay apart.
        let Some(schema_field) = schema.fields.iter_mut().find(|entry| entry.name == field) else {
            return Err(CassieError::Unsupported(format!(
                "field '{field}' not found in collection '{collection}'"
            )));
        };
        schema_field.data_type.clone_from(&data_type);

        let mut row_schema = Self::load_row_schema_from_tx(tx, &collection)?
            .unwrap_or_else(|| RowSchema::from_schema(&schema));
        let Some(row_field) = row_schema
            .fields
            .iter_mut()
            .find(|entry| !entry.retired && entry.name == field)
        else {
            return Err(CassieError::Unsupported(format!(
                "field '{field}' not found in row schema for '{collection}'"
            )));
        };
        row_field.data_type = data_type;
        row_schema.schema_version = row_schema.schema_version.saturating_add(1);
        Self::save_row_schema_to_tx(tx, &collection, &row_schema)?;
        Self::update_projection_schema_version_to_tx(tx, &collection, row_schema.schema_version)?;
        tx.put(
            schema_key,
            serde_json::to_vec(&schema).map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)
    }
}

#[cfg(test)]
#[path = "descriptor_tests.rs"]
mod tests;

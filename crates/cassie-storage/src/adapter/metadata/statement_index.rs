//! Resolve exact scalar index authority from the pinned statement snapshot.
use std::sync::Arc;

use super::{CassieError, FieldConstraint, IndexKind, IndexMeta, Midge};
use crate::adapter::schema_cleanup::guard_decode;
use crate::adapter::{
    key_encoding, AdapterTransaction, CollectionMeta, CollectionStorageMode, DataReadTransaction,
    DataType, RowSchema, StorageRequestContext,
};

/// A verified `RowStore` index and the pinned owner of its uncovered rows.
#[doc(hidden)]
pub struct StatementRowStoreIndex<'a> {
    pub(in crate::adapter) midge: &'a Midge,
    pub(in crate::adapter) collection: &'a str,
    pub(in crate::adapter) tx: DataReadTransaction,
    pub(in crate::adapter) schema: guard_decode::Decoded<Arc<RowSchema>>,
    index: guard_decode::Decoded<Arc<IndexMeta>>,
}

impl StatementRowStoreIndex<'_> {
    /// Return the verified physical locator to the existing scalar cursor.
    #[doc(hidden)]
    #[must_use]
    pub fn index(&self) -> &IndexMeta {
        &self.index.value
    }

    /// Validate a field used by uncovered conversion against this pinned descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_row_field(&self, name: &str, data_type: &DataType) -> bool {
        self.schema
            .value
            .fields
            .iter()
            .any(|field| !field.retired && field.name == name && &field.data_type == data_type)
    }
}

impl Midge {
    /// Verify a bound scalar index against exact keys in the active ordinary statement.
    ///
    /// # Errors
    /// Returns storage, descriptor, or request errors while reading the exact keys.
    #[doc(hidden)]
    pub fn statement_row_store_index<'a>(
        &'a self,
        expected: &'a IndexMeta,
        relation_id: u64,
        primary_key: &str,
        required_keys: &[(&str, &DataType)],
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<StatementRowStoreIndex<'a>>, CassieError> {
        let Some(tx) = self.statement_index_read(&expected.collection, controls)? else {
            return Ok(None);
        };
        let Some(record) = Self::pinned_scalar_index_record(&tx, expected, relation_id, controls)?
        else {
            return Ok(None);
        };
        let collection = expected.collection.as_str();
        let Some(schema) = Self::pinned_row_store_index_schema(
            &tx,
            collection,
            relation_id,
            primary_key,
            required_keys,
            controls,
        )?
        else {
            return Ok(None);
        };
        controls.check_interruption()?;
        Ok(Some(StatementRowStoreIndex {
            midge: self,
            collection,
            tx,
            schema,
            index: record,
        }))
    }

    /// Verifies that a scalar index locator belongs to the installed statement snapshot.
    /// Both row and column layouts use the same durable scalar index descriptor.
    ///
    /// # Errors
    /// Returns storage, descriptor, or request errors while reading the exact key.
    #[doc(hidden)]
    pub fn statement_scalar_index_locator(
        &self,
        expected: &IndexMeta,
        relation_id: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<(u64, u64)>, CassieError> {
        let Some(tx) = self.statement_index_read(&expected.collection, controls)? else {
            return Ok(None);
        };
        let Some(record) = Self::pinned_scalar_index_record(&tx, expected, relation_id, controls)?
        else {
            return Ok(None);
        };
        controls.check_interruption()?;
        Ok(record.value.relation_id().zip(record.value.storage_id()))
    }

    /// Verify the field types and NOT NULL trailing keys used by a scalar join.
    ///
    /// # Errors
    /// Returns storage, descriptor, or request errors while reading the exact keys.
    #[doc(hidden)]
    pub fn statement_scalar_join_schema_matches<'a>(
        &self,
        collection: &str,
        relation_id: u64,
        required_fields: impl IntoIterator<Item = (&'a str, &'a DataType)>,
        not_null_suffix: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<bool, CassieError> {
        let Some(tx) = self.statement_index_read(collection, controls)? else {
            return Ok(false);
        };
        let Some(schema) = Self::pinned_row_schema(&tx, collection, controls)? else {
            return Ok(false);
        };
        if relation_id == 0
            || schema.value.relation_id != relation_id
            || !required_fields.into_iter().all(|(name, data_type)| {
                schema.value.fields.iter().any(|field| {
                    !field.retired && field.name == name && &field.data_type == data_type
                })
            })
        {
            return Ok(false);
        }
        if not_null_suffix.is_empty() {
            return Ok(true);
        }
        let Some(constraints) = Self::pinned_constraints(&tx, collection, controls)? else {
            return Ok(false);
        };
        Ok(not_null_suffix.iter().all(|key| {
            constraints.value.iter().any(|constraint| {
                cassie_sql::column_identifier::ColumnIdentifierPath::matches_stored_field(
                    key,
                    &constraint.field,
                ) && (constraint.not_null || constraint.primary_key)
            })
        }))
    }

    fn statement_index_read(
        &self,
        collection: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<DataReadTransaction>, CassieError> {
        controls.check_interruption()?;
        self.publication.ensure_recovered()?;
        if self.has_staged_transactional_ddl_scope() {
            return Ok(None);
        }
        let Some(database) = crate::catalog::relation_database_name(collection) else {
            return Ok(None);
        };
        Ok(self
            .statement_data_read(&database)
            .filter(|tx| !tx.uses_current_descriptors()))
    }

    fn pinned_scalar_index_record(
        tx: &AdapterTransaction,
        expected: &IndexMeta,
        relation_id: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<guard_decode::Decoded<Arc<IndexMeta>>>, CassieError> {
        let Some(catalog_oid) = expected.catalog_oid().filter(|oid| *oid != 0) else {
            return Ok(None);
        };
        if expected.kind != IndexKind::Scalar
            || relation_id == 0
            || expected.relation_id().is_some_and(|id| id != relation_id)
        {
            return Ok(None);
        }
        let collection = expected.collection.as_str();
        // The exact metadata key is bounded by escaped identifiers plus framing.
        let key_bytes = collection
            .len()
            .checked_add(expected.name.len())
            .and_then(|size| size.checked_mul(4))
            .and_then(|size| size.checked_add(128))
            .ok_or_else(|| {
                CassieError::ResourceLimit("index descriptor key size overflow".to_owned())
            })?;
        let _key_memory = controls.reserve_query_memory(key_bytes)?;
        let Some(raw) = tx
            .get(&Self::index_key(collection, &expected.name))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        let record =
            guard_decode::decode_shared::<IndexMeta>(&raw, Some(controls), "index metadata")?;
        let actual = &record.value;
        cassie_sql::definition_guard::version(actual.definition_semantics_version)?;
        cassie_sql::definition_guard::index(
            actual.definition_semantics_version,
            &actual.expressions,
            actual.predicate.as_deref(),
        )?;
        if actual.collection != collection
            || actual.name != expected.name
            || actual.catalog_oid() != Some(catalog_oid)
            || actual.relation_id() != Some(relation_id)
            || actual.storage_id().is_none_or(|id| {
                id == 0 || expected.storage_id().is_some_and(|expected| id != expected)
            })
            || !actual.read_definition_matches(expected)
        {
            return Ok(None);
        }
        Ok(Some(record))
    }

    fn pinned_row_store_index_schema(
        tx: &AdapterTransaction,
        collection: &str,
        relation_id: u64,
        primary_key: &str,
        required_keys: &[(&str, &DataType)],
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<guard_decode::Decoded<Arc<RowSchema>>>, CassieError> {
        let Some(raw) = tx
            .get(&key_encoding::collection_metadata_key(collection))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        let metadata =
            guard_decode::decode::<CollectionMeta>(&raw, Some(controls), "collection metadata")?;
        if metadata.value.storage_id != relation_id
            || metadata.value.storage_mode != CollectionStorageMode::RowStore
        {
            return Ok(None);
        }
        drop(metadata);
        let Some(schema) = Self::pinned_row_schema(tx, collection, controls)? else {
            return Ok(None);
        };
        if schema.value.relation_id != relation_id
            || !required_keys.iter().all(|(name, data_type)| {
                schema.value.fields.iter().any(|field| {
                    !field.retired && field.name == *name && &field.data_type == *data_type
                })
            })
        {
            return Ok(None);
        }
        let Some(constraints) = Self::pinned_constraints(tx, collection, controls)? else {
            return Ok(None);
        };
        // Ordinary CREATE TABLE can keep nullable bits in its physical row
        // descriptor. SQL constraints are the durable NOT NULL authority.
        let mut keys = constraints
            .value
            .iter()
            .filter(|constraint| constraint.primary_key);
        if keys.next().is_none_or(|key| key.field != primary_key) || keys.next().is_some() {
            return Ok(None);
        }
        let not_null = required_keys.iter().all(|(field, _)| {
            constraints.value.iter().any(|constraint| {
                constraint.field == *field && (constraint.not_null || constraint.primary_key)
            })
        });
        Ok(not_null.then_some(schema))
    }

    fn pinned_row_schema(
        tx: &AdapterTransaction,
        collection: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<guard_decode::Decoded<Arc<RowSchema>>>, CassieError> {
        tx.get(&Self::row_schema_key(collection))
            .map_err(CassieError::from)?
            .map(|raw| guard_decode::decode_shared(&raw, Some(controls), "row schema"))
            .transpose()
    }

    fn pinned_constraints(
        tx: &AdapterTransaction,
        collection: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<guard_decode::Decoded<Arc<Vec<FieldConstraint>>>>, CassieError> {
        let Some(raw) = tx
            .get(&Self::constraints_key(collection))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        let constraints = guard_decode::decode_shared::<Vec<FieldConstraint>>(
            &raw,
            Some(controls),
            "constraint metadata",
        )?;
        for constraint in constraints.value.iter() {
            cassie_sql::definition_guard::version(constraint.definition_semantics_version)?;
        }
        Ok(Some(constraints))
    }
}

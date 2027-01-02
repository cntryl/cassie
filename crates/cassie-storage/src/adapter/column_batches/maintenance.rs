//! One generation and one debt marker fence the complete visible index set.

use super::{
    incremental::ChangedRows, validation::compatible_maintenance_manifest, CassieError, IndexKind,
    IndexMeta, Midge, Query,
};
use crate::adapter::maintenance::{ColumnChanges, COLUMN_BATCH_ARTIFACT};
use crate::adapter::AdapterTransaction;
use crate::row_blob::RowSchema;

struct ExpectedRecord {
    key: Vec<u8>,
    raw: Option<bytes::Bytes>,
}

impl ExpectedRecord {
    fn capture(tx: &AdapterTransaction, key: Vec<u8>) -> Result<Self, CassieError> {
        let raw = tx.get(&key).map_err(CassieError::from)?;
        Ok(Self { key, raw })
    }

    fn fence(&self, tx: &mut AdapterTransaction) -> Result<(), CassieError> {
        if tx.get(&self.key).map_err(CassieError::from)? != self.raw {
            return Err(column_conflict());
        }
        if tx.publishes_natively() {
            tx.assert_value(self.key.clone(), self.raw.as_ref().map(|raw| raw.to_vec()))
                .map_err(CassieError::from)?;
        }
        Ok(())
    }
}

struct ColumnMaintenance {
    generation: u64,
    generation_record: ExpectedRecord,
    schema: ExpectedRecord,
    legacy_schema: Option<ExpectedRecord>,
    collection: ExpectedRecord,
    debt: ExpectedRecord,
}

impl ColumnMaintenance {
    fn observe(
        tx: &AdapterTransaction,
        collection: &str,
        debt: ExpectedRecord,
    ) -> Result<Self, CassieError> {
        let schema = ExpectedRecord::capture(tx, Midge::row_schema_key(collection))?;
        let legacy_schema = schema
            .raw
            .is_none()
            .then(|| ExpectedRecord::capture(tx, Midge::collection_schema_key(collection)))
            .transpose()?;
        Ok(Self {
            generation: Midge::load_collection_generation_from_tx(tx, collection)?,
            generation_record: ExpectedRecord::capture(
                tx,
                Midge::collection_generation_key(collection),
            )?,
            schema,
            legacy_schema,
            collection: ExpectedRecord::capture(tx, Midge::collection_metadata_key(collection))?,
            debt,
        })
    }

    fn fence(&self, tx: &mut AdapterTransaction) -> Result<(), CassieError> {
        self.generation_record.fence(tx)?;
        self.schema.fence(tx)?;
        if let Some(legacy) = &self.legacy_schema {
            legacy.fence(tx)?;
        }
        self.collection.fence(tx)?;
        self.debt.fence(tx)
    }
}

type IndexDefinitions = Vec<(IndexMeta, ExpectedRecord)>;

fn index_definitions(
    tx: &AdapterTransaction,
    collection: &str,
) -> Result<IndexDefinitions, CassieError> {
    let query = Query::new().prefix(Midge::index_collection_prefix(collection).into());
    let entries = tx.scan(&query).map_err(CassieError::from)?;
    let mut indexes = Vec::new();
    for entry in entries {
        let (key, raw) = entry.map_err(CassieError::from)?;
        if let Some(index) = Midge::decode_index_definition(&raw)? {
            if index.collection == collection && index.kind == IndexKind::Column {
                indexes.push((
                    index,
                    ExpectedRecord {
                        key: key.to_vec(),
                        raw: Some(raw),
                    },
                ));
            }
        }
    }
    Ok(indexes)
}

fn current_manifest_record(
    tx: &AdapterTransaction,
    index: &IndexMeta,
    schema: &RowSchema,
    generation: u64,
) -> Result<Option<ExpectedRecord>, CassieError> {
    let (relation_id, index_id) = Midge::column_batch_storage_ids(index)?;
    let record =
        ExpectedRecord::capture(tx, Midge::column_batch_metadata_key(relation_id, index_id))?;
    let Some(raw) = &record.raw else {
        return Ok(None);
    };
    Ok(
        compatible_maintenance_manifest(raw, index, schema, generation)?
            .is_some()
            .then_some(record),
    )
}

fn all_manifests_current(
    tx: &AdapterTransaction,
    indexes: &IndexDefinitions,
    schema: &RowSchema,
    generation: u64,
) -> Result<bool, CassieError> {
    for (index, _) in indexes {
        if current_manifest_record(tx, index, schema, generation)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn column_conflict() -> CassieError {
    CassieError::from(cntryl_midge::MidgeError::WriteConflict(
        "column index maintenance proof changed".to_owned(),
    ))
}

impl Midge {
    pub(in crate::adapter) fn finish_column_batch_debt(
        &self,
        collection: &str,
        allow_incremental: bool,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let mut tx = self.begin_data_rw_tx_for(&collection)?;
        let debt = ExpectedRecord::capture(
            &tx,
            Self::maintenance_debt_key(&collection, COLUMN_BATCH_ARTIFACT),
        )?;
        let indexes = index_definitions(&tx, &collection)?;
        if debt.raw.is_none() && indexes.is_empty() {
            return Ok(());
        }
        let observed = ColumnMaintenance::observe(&tx, &collection, debt)?;
        if indexes.is_empty() {
            observed.fence(&mut tx)?;
            tx.delete(observed.debt.key).map_err(CassieError::from)?;
            return tx
                .commit(self.write_options_buffered())
                .map_err(CassieError::from);
        }

        let schema = Self::row_schema_from_descriptor_tx(&tx, &collection)?;
        // A second callback can arrive after another writer finished the debt.
        // An absent marker alone does not prove that the visible indexes did.
        if allow_incremental
            && observed.debt.raw.is_none()
            && all_manifests_current(&tx, &indexes, &schema, observed.generation)?
        {
            return Ok(());
        }

        let pending = observed
            .debt
            .raw
            .as_deref()
            .filter(|_| allow_incremental)
            .and_then(|raw| {
                ColumnChanges::from_debt(raw, &collection, observed.generation, &schema)
            });
        if let Some(pending) = pending {
            observed.fence(&mut tx)?;
            let changed = ChangedRows {
                base_generation: pending.base_generation,
                target_generation: observed.generation,
                ids: &pending.ids,
            };
            let mut work = Vec::with_capacity(indexes.len());
            for (index, definition) in &indexes {
                definition.fence(&mut tx)?;
                let Some(staged) =
                    self.stage_incremental_column_index(&mut tx, index, &schema, &changed)?
                else {
                    break;
                };
                work.push(staged);
            }
            if work.len() == indexes.len() {
                #[cfg(test)]
                super::incremental_tests::before_column_publish(self);
                tx.delete(observed.debt.key).map_err(CassieError::from)?;
                tx.commit(self.write_options_buffered())
                    .map_err(CassieError::from)?;
                for index_work in work {
                    index_work.record(self);
                }
                return Ok(());
            }
        }
        drop(tx);
        self.rebuild_columns_with_fence(&collection, &observed, &indexes)
    }

    fn rebuild_columns_with_fence(
        &self,
        collection: &str,
        observed: &ColumnMaintenance,
        indexes: &IndexDefinitions,
    ) -> Result<(), CassieError> {
        for (index, definition) in indexes {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            observed.fence(&mut tx)?;
            definition.fence(&mut tx)?;
            let schema = Self::row_schema_from_descriptor_tx(&tx, collection)?;
            let mut documents = self.scan_documents_from_tx(&tx, collection, &schema)?;
            documents.sort_by(|left, right| left.id.cmp(&right.id));
            let encoded = Self::stage_rebuilt_column_index(
                &mut tx,
                index,
                &documents,
                &schema,
                observed.generation,
            )?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
            self.record_column_batch_build(&encoded, true, 0, documents.len());
            #[cfg(test)]
            super::incremental_tests::after_column_rebuild(self);
        }
        if observed.debt.raw.is_some() {
            self.clear_rebuilt_column_debt(collection, observed)?;
        }
        Ok(())
    }

    fn clear_rebuilt_column_debt(
        &self,
        collection: &str,
        observed: &ColumnMaintenance,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        observed.fence(&mut tx)?;
        let schema = Self::row_schema_from_descriptor_tx(&tx, collection)?;
        for (index, definition) in index_definitions(&tx, collection)? {
            definition.fence(&mut tx)?;
            let Some(manifest) =
                current_manifest_record(&tx, &index, &schema, observed.generation)?
            else {
                return Err(column_conflict());
            };
            manifest.fence(&mut tx)?;
        }
        tx.delete(observed.debt.key.clone())
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}

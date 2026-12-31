//! One database Data snapshot for derived rollup reads and publication assertions.

use super::{
    ControlledTimeSeriesDocumentScanOutcome, ControlledTimeSeriesIndexScanOutcome,
    StorageRequestContext,
};
use crate::adapter::key_encoding;
use crate::adapter::maintenance::{MaintenanceDebt, ROLLUP_ARTIFACT};
use crate::adapter::{
    AdapterTransaction, CassieError, DocumentWriteBatchOptions, Midge, TransactionMode,
};
use crate::catalog::{IndexMeta, RollupMeta};
use crate::row_blob::RowSchema;

type ExpectedDataValue = (Vec<u8>, Option<Vec<u8>>);

/// The source, index row descriptors and publication inputs share one Midge view.
pub struct RollupSourceRead<'a> {
    midge: &'a Midge,
    tx: AdapterTransaction,
    database: String,
    source: String,
    generation: u64,
    row_schema: RowSchema,
    column_store: bool,
}

impl Midge {
    /// Pins the committed source and its publication proof in the owning Data family.
    /// # Errors
    /// Returns an error if the source metadata or its snapshot cannot be read.
    pub fn begin_rollup_source_read(
        &self,
        source: &str,
    ) -> Result<RollupSourceRead<'_>, CassieError> {
        let source = self.canonical_collection_name(source);
        let database = crate::catalog::relation_database_name(&source)
            .unwrap_or_else(|| self.default_database.clone());
        let tx = self.begin_raw_database_adapter_tx(&database, TransactionMode::ReadOnly)?;
        let generation = Self::load_collection_generation_from_tx(&tx, &source)?;
        let row_schema = Self::row_schema_from_descriptor_tx(&tx, &source)?;
        let column_store = Self::load_collection_metadata_from_tx(&tx, &source)?
            .is_some_and(|meta| meta.storage_mode.uses_column_store_storage());
        Ok(RollupSourceRead {
            midge: self,
            tx,
            database,
            source,
            generation,
            row_schema,
            column_store,
        })
    }

    /// Tests the rollup definition against the same snapshot that reads its output.
    /// # Errors
    /// Returns an error if the pinned definition cannot be read or decoded.
    pub fn statement_rollup_matches(&self, meta: &RollupMeta) -> Result<bool, CassieError> {
        let source = self.canonical_collection_name(&meta.source_collection);
        let database = crate::catalog::relation_database_name(&source)
            .unwrap_or_else(|| self.default_database.clone());
        let Some(tx) = self
            .statement_data_read(&database)
            .filter(|tx| !tx.uses_current_descriptors())
        else {
            return Ok(false);
        };
        rollup_matches(self, &tx, meta)
    }
}

impl RollupSourceRead<'_> {
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn relation_id(&self) -> u64 {
        self.row_schema.relation_id
    }

    /// Compares a candidate with the persisted definition and cursor at this read.
    /// # Errors
    /// Returns an error if the stored definition cannot be read or decoded.
    pub fn matches_rollup(&self, meta: &RollupMeta) -> Result<bool, CassieError> {
        rollup_matches(self.midge, &self.tx, meta)
    }

    /// Reads a group of this rollup's row-store output in the pinned view.
    /// # Errors
    /// Returns an error if the output descriptor or stored row is invalid.
    pub fn prior_group(
        &self,
        output: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, CassieError> {
        let output = self.midge.canonical_collection_name(output);
        let schema = Midge::row_schema_from_descriptor_tx(&self.tx, &output)?;
        let raw = match self
            .tx
            .get(&Midge::row_key(schema.relation_id, id))
            .map_err(CassieError::from)?
        {
            Some(raw) => Some(raw),
            None => self
                .tx
                .get(&Midge::doc_key(&output, id))
                .map_err(CassieError::from)?,
        };
        let Some(raw) = raw else {
            return Ok(None);
        };
        crate::adapter::decode_row_with_hooks(&schema, &raw, self.tx.value_hooks()).map(Some)
    }

    /// Reads a time-series bucket and its source documents in this same view.
    /// # Errors
    /// Returns an error on request interruption or invalid on-disk data.
    pub fn scan_bucket(
        &self,
        index: &IndexMeta,
        partition: &str,
        lower: i64,
        upper: i64,
        fields: &[String],
        controls: &StorageRequestContext<'_>,
    ) -> Result<ControlledTimeSeriesDocumentScanOutcome, CassieError> {
        let index = self.midge.resolved_time_series_index(index)?;
        if index.collection != self.source || index.relation_id() != Some(self.relation_id()) {
            return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                "rollup-index-source-changed",
            ));
        }
        let hits = match self.midge.scan_controlled_time_series_in(
            &self.tx,
            &index,
            Some(partition),
            (Some(lower), Some(upper)),
            None,
            controls,
        )? {
            ControlledTimeSeriesIndexScanOutcome::Native(report) => report,
            ControlledTimeSeriesIndexScanOutcome::Fallback(reason) => {
                return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(reason));
            }
        };
        self.midge.scan_controlled_hit_documents_in(
            &index,
            (&self.tx, &self.row_schema, self.column_store),
            &hits.hits,
            fields,
            controls,
        )
    }

    /// Adds the rollup and source assertions alongside the replacement output.
    /// For a full refresh the output gate protects the known Building definition
    /// that this publication wrote after the source snapshot was captured.
    /// # Errors
    /// Returns an error if an expected value cannot be read or serialized.
    pub fn stage_publication(
        &self,
        options: &mut DocumentWriteBatchOptions,
        meta: &RollupMeta,
        building: Option<&RollupMeta>,
        index: Option<&IndexMeta>,
    ) -> Result<(), CassieError> {
        for (key, value) in self.source_values()? {
            options.assert_data_value(key, value);
        }
        if let Some(index) = index {
            let (key, value) = self.value(Midge::index_key(&self.source, &index.name))?;
            options.assert_data_value(key, value);
        }
        let (database, key, value) = self.midge.rollup_data_write(meta)?;
        let previous = match building {
            Some(building) => Some(self.midge.rollup_data_write(building)?.2),
            None => self.value(key.clone())?.1,
        };
        options.assert_data_value(key.clone(), previous);
        options.data_database = Some(database);
        options.additional_data_writes.push((key, Some(value)));
        Ok(())
    }

    /// Removes the observed debt in the publication itself, which fences it. Only
    /// for a source whose single rollup this publication makes current.
    /// # Errors
    /// Returns an error if the observed debt cannot be read.
    pub fn stage_debt_retirement(
        &self,
        options: &mut DocumentWriteBatchOptions,
    ) -> Result<(), CassieError> {
        let (key, value) =
            self.value(Midge::maintenance_debt_key(&self.source, ROLLUP_ARTIFACT))?;
        if value.is_some() {
            options.additional_data_writes.push((key, None));
        }
        Ok(())
    }

    /// Publishes the Building definition before replacing any output.
    /// # Errors
    /// Returns an error if the pinned source or previous definition changed.
    pub fn publish_building(&self, meta: &RollupMeta) -> Result<(), CassieError> {
        self.midge.validate_rollup_metadata(meta)?;
        let (_, key, value) = self.midge.rollup_data_write(meta)?;
        let mut tx = self.begin_asserted_source_write()?;
        let (key, previous) = self.value(key)?;
        tx.assert_value(key.clone(), previous)
            .map_err(CassieError::from)?;
        tx.put(key, value, None).map_err(CassieError::from)?;
        tx.commit(self.midge.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// Retires exactly the observed debt after every affected rollup published.
    /// # Errors
    /// Returns an error when an assertion failed or the cleanup could not commit.
    pub fn clear_debt(&self) -> Result<(), CassieError> {
        let debt_key = Midge::maintenance_debt_key(&self.source, ROLLUP_ARTIFACT);
        if self.value(debt_key.clone())?.1.is_none() {
            return Ok(());
        }
        let is_retired = self
            .midge
            .begin_raw_database_adapter_tx(&self.database, TransactionMode::ReadOnly)?
            .get(&debt_key)
            .map_err(CassieError::from)?
            .is_none();
        if is_retired {
            return Ok(());
        }
        let mut tx = self.begin_asserted_source_write()?;
        tx.delete(debt_key).map_err(CassieError::from)?;
        tx.commit(self.midge.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// Records a retry only while this refresh still owns the observed source debt.
    /// # Errors
    /// Returns an error if an assertion fails or the record cannot be committed.
    pub fn record_failure(&self) -> Result<(), CassieError> {
        let (key, previous) =
            self.value(Midge::maintenance_debt_key(&self.source, ROLLUP_ARTIFACT))?;
        let debt = MaintenanceDebt::failure(
            &self.source,
            ROLLUP_ARTIFACT,
            self.generation,
            previous.as_deref(),
        );
        let mut tx = self.begin_asserted_source_write()?;
        tx.put(key, serde_json::to_vec(&debt)?, None)
            .map_err(CassieError::from)?;
        tx.commit(self.midge.write_options_buffered())
            .map_err(CassieError::from)
    }

    fn begin_asserted_source_write(&self) -> Result<AdapterTransaction, CassieError> {
        let mut tx = self
            .midge
            .begin_raw_database_adapter_tx(&self.database, TransactionMode::ReadWrite)?;
        for (key, value) in self.source_values()? {
            tx.assert_value(key, value).map_err(CassieError::from)?;
        }
        Ok(tx)
    }

    fn source_values(&self) -> Result<[ExpectedDataValue; 5], CassieError> {
        Ok([
            self.value(Midge::collection_generation_key(&self.source))?,
            self.value(Midge::row_schema_key(&self.source))?,
            self.value(Midge::collection_schema_key(&self.source))?,
            self.value(key_encoding::collection_metadata_key(&self.source))?,
            self.value(Midge::maintenance_debt_key(&self.source, ROLLUP_ARTIFACT))?,
        ])
    }

    fn value(&self, key: Vec<u8>) -> Result<ExpectedDataValue, CassieError> {
        let value = self
            .tx
            .get(&key)
            .map_err(CassieError::from)?
            .map(|raw| raw.to_vec());
        Ok((key, value))
    }
}

fn rollup_matches(
    midge: &Midge,
    tx: &AdapterTransaction,
    meta: &RollupMeta,
) -> Result<bool, CassieError> {
    let meta = midge.canonical_rollup_metadata(meta);
    let Some(raw) = tx
        .get(&Midge::rollup_key(&meta.name))
        .map_err(CassieError::from)?
    else {
        return Ok(false);
    };
    let stored: RollupMeta = serde_json::from_slice(&raw)
        .map_err(|error| CassieError::Parse(format!("invalid rollup definition: {error}")))?;
    Ok(stored == meta)
}

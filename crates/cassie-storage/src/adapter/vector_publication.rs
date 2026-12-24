use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::documents::DocumentWriteBatchReport;
use super::index_publication::{IndexPublicationState, PendingIndexPublication};
use super::{
    collect_scan, key_encoding, CassieError, DocumentWriteBatchOptions, DocumentWriteOp, IndexKind,
    IndexMeta, Midge, Query, VectorIndexRecord,
};

use super::failure_points::vector_batch_size;

/// Staging transactions are bounded by bytes as well as rows: at 768 dimensions a 5,000-row
/// batch is about 50 MB, which floods the memtable and stalls the writes that follow.
const STAGING_TX_BYTE_BUDGET: usize = 4 * 1024 * 1024;
const STAGING_OP_OVERHEAD_BYTES: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct PendingVectorBackfill {
    version: u32,
    publication_id: String,
    vector_index: VectorIndexRecord,
    row_count: usize,
    row_digest: Vec<u8>,
    source_generation: u64,
    publish_sql_index: bool,
    record_rollup_maintenance_debt: bool,
    record_materialized_projection_maintenance_debt: bool,
}

impl PendingVectorBackfill {
    pub(super) fn validate(
        &self,
        publication: &PendingIndexPublication,
    ) -> Result<(), CassieError> {
        if self.version != 1
            || self.vector_index.collection != publication.index.collection
            || publication.index.kind != IndexKind::Vector
            || self.vector_index.field != publication.index.field
            || self.source_generation != publication.target_generation
            || uuid::Uuid::parse_str(&self.publication_id).is_err()
        {
            return Err(CassieError::Parse(
                "invalid vector backfill publication version or identity".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct BackfillRow {
    id: String,
    payload: serde_json::Value,
}

impl Midge {
    ///
    /// # Errors
    /// Returns an error when index preparation, backfill, or publication fails.
    pub fn publish_vector_index_with_backfill(
        &self,
        index: &VectorIndexRecord,
        sql_index: Option<&IndexMeta>,
        rows: Vec<(String, serde_json::Value)>,
        options: &DocumentWriteBatchOptions,
    ) -> Result<DocumentWriteBatchReport, CassieError> {
        let collection = self.canonical_collection_name(&index.collection);
        if sql_index.is_some_and(|metadata| {
            self.canonical_collection_name(&metadata.collection) != collection
                || metadata.field != index.field
                || metadata.kind != IndexKind::Vector
        }) {
            return Err(CassieError::Parse(
                "SQL index metadata must match the vector collection, field, and kind".to_owned(),
            ));
        }
        self.with_collection_write_gates(std::slice::from_ref(&collection), || {
            let mut index = index.clone();
            index.collection.clone_from(&collection);
            self.publish_vector_backfill_locked(index, sql_index, rows, options)
        })
    }

    fn publish_vector_backfill_locked(
        &self,
        index: VectorIndexRecord,
        sql_index: Option<&IndexMeta>,
        rows: Vec<(String, serde_json::Value)>,
        options: &DocumentWriteBatchOptions,
    ) -> Result<DocumentWriteBatchReport, CassieError> {
        self.ensure_no_pending_vector_publication(&index.collection)?;
        let publication_id = uuid::Uuid::new_v4().to_string();
        let metadata = sql_index.map_or_else(
            || {
                let mut metadata = IndexMeta {
                    definition_semantics_version: 0,
                    collection: index.collection.clone(),
                    name: format!("__rest_vector_{publication_id}"),
                    field: index.field.clone(),
                    fields: vec![index.field.clone()],
                    expressions: Vec::new(),
                    include_fields: Vec::new(),
                    predicate: None,
                    kind: IndexKind::Vector,
                    unique: false,
                    options: BTreeMap::new(),
                };
                metadata.set_relation_id(self.index_publication_relation_id(&index.collection)?);
                Ok(metadata)
            },
            |metadata| self.prepare_index_metadata(metadata),
        )?;
        let rows = rows
            .into_iter()
            .map(|(id, payload)| BackfillRow { id, payload })
            .collect::<Vec<_>>();
        let source_generation = self.collection_generation(&index.collection)?;
        let mut digest = Sha256::new();
        let mut staged = Vec::new();
        let mut staged_bytes = 0usize;
        for (ordinal, row) in rows.iter().enumerate() {
            let ordinal = u64::try_from(ordinal).map_err(parse_error)?;
            let value = serde_json::to_vec(row).map_err(parse_error)?;
            digest.update(
                u64::try_from(value.len())
                    .map_err(parse_error)?
                    .to_be_bytes(),
            );
            digest.update(&value);
            let key = key_encoding::vector_backfill_row_key(&publication_id, ordinal);
            let cost = STAGING_OP_OVERHEAD_BYTES
                .saturating_add(key.len())
                .saturating_add(value.len());
            if !staged.is_empty()
                && (staged.len() >= vector_batch_size()
                    || staged_bytes.saturating_add(cost) > STAGING_TX_BYTE_BUDGET)
            {
                self.commit_backfill_staging(&index.collection, &staged)?;
                staged.clear();
                staged_bytes = 0;
            }
            staged.push((key, value));
            staged_bytes = staged_bytes.saturating_add(cost);
        }
        if !staged.is_empty() {
            self.commit_backfill_staging(&index.collection, &staged)?;
        }
        let publication = PendingIndexPublication {
            state: IndexPublicationState::Prepared,
            index: metadata,
            target_generation: source_generation,
            vector_backfill: Some(PendingVectorBackfill {
                version: 1,
                publication_id,
                vector_index: index,
                row_count: rows.len(),
                row_digest: digest.finalize().to_vec(),
                source_generation,
                publish_sql_index: sql_index.is_some(),
                record_rollup_maintenance_debt: options.record_rollup_maintenance_debt,
                record_materialized_projection_maintenance_debt: options
                    .record_materialized_projection_maintenance_debt,
            }),
        };
        let mut tx = self.begin_data_rw_tx_for(&publication.index.collection)?;
        tx.put(
            Self::index_publication_key(&publication.index.collection, &publication.index.name),
            serde_json::to_vec(&publication).map_err(parse_error)?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        #[cfg(test)]
        super::index_publication::replay_tests::after_vector_journal();
        super::check_index_publication_failure_point()
            .map_err(|error| recoverable_publication(&publication, &error))?;
        self.publish_pending_vector_index(&publication)
            .map_err(|error| self.end_failed_vector_publication(&publication, error))
    }

    /// The error of a statement that could not publish its vector index. It
    /// keeps nothing while its rows are not written. Once they are, only the
    /// journal can still finish the index.
    fn end_failed_vector_publication(
        &self,
        publication: &PendingIndexPublication,
        error: CassieError,
    ) -> CassieError {
        match self.discard_unapplied_vector_publication(publication) {
            Ok(true) => error,
            Ok(false) => recoverable_publication(publication, &error),
            Err(cleanup) => recoverable_publication(publication, &cleanup),
        }
    }

    /// Removes a publication whose rows were not written, and returns whether it
    /// was one. Neither the deadline nor the cancel request of the statement
    /// stops this.
    fn discard_unapplied_vector_publication(
        &self,
        publication: &PendingIndexPublication,
    ) -> Result<bool, CassieError> {
        let _cleanup = super::NativePublicationControlScope::terminal_completion();
        let _fresh_reads = super::NativeStatementReadScope::enter(None, None);
        let Some(pending) = publication.vector_backfill.as_ref() else {
            return Ok(false);
        };
        let collection = &pending.vector_index.collection;
        let field = &pending.vector_index.field;
        let marker = key_encoding::vector_backfill_applied_key(&pending.publication_id);
        let tx = self.begin_data_readonly_tx_for(collection)?;
        if tx.get(&marker).map_err(CassieError::from)?.is_some() {
            return Ok(false);
        }
        drop(tx);
        if self.get_vector_index(collection, field)?.is_none() {
            self.delete_vector_sidecars(collection, field)?;
        }
        self.discard_vector_backfill_staging(collection, pending)?;
        self.discard_prepared_index_publication(
            &publication.index.collection,
            &publication.index.name,
        )?;
        Ok(true)
    }

    /// Commits one staging transaction, rebuilt on each write-stall retry.
    fn commit_backfill_staging(
        &self,
        collection: &str,
        staged: &[(Vec<u8>, Vec<u8>)],
    ) -> Result<(), CassieError> {
        super::vector_indexes::retry_bulk_write_stall(|| {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for (key, value) in staged {
                tx.put(key.clone(), value.clone(), None)
                    .map_err(CassieError::from)?;
            }
            // Injected storage failures stay aimed at the data commit that follows staging.
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })
    }

    fn ensure_no_pending_vector_publication(&self, collection: &str) -> Result<(), CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        for (_, raw) in collect_scan(
            tx.scan(&Query::new().prefix(Self::index_publication_prefix().into()))
                .map_err(CassieError::from)?,
        )? {
            let pending: PendingIndexPublication =
                serde_json::from_slice(&raw).map_err(parse_error)?;
            if pending.index.collection == collection && pending.vector_backfill.is_some() {
                return Err(CassieError::Storage(format!("pending vector publication for '{collection}' requires recovery before another index build")));
            }
        }
        Ok(())
    }

    pub(super) fn publish_pending_vector_index(
        &self,
        publication: &PendingIndexPublication,
    ) -> Result<DocumentWriteBatchReport, CassieError> {
        let pending = publication
            .vector_backfill
            .as_ref()
            .ok_or_else(|| CassieError::Parse("missing vector backfill publication".to_string()))?;
        pending.validate(publication)?;
        let rows = self.load_vector_backfill_rows(pending)?;
        let marker = key_encoding::vector_backfill_applied_key(&pending.publication_id);
        let tx = self.begin_data_readonly_tx_for(&pending.vector_index.collection)?;
        let applied = match tx.get(&marker).map_err(CassieError::from)? {
            Some(value) if value == pending.publication_id.as_bytes() => true,
            Some(_) => {
                return Err(CassieError::Parse(
                    "invalid vector backfill applied marker".to_string(),
                ))
            }
            None => false,
        };
        drop(tx);
        let expected_generation = if applied {
            pending.source_generation.checked_add(1).ok_or_else(|| {
                CassieError::Storage("vector backfill generation overflow".to_string())
            })?
        } else {
            pending.source_generation
        };
        if self.collection_generation(&pending.vector_index.collection)? != expected_generation {
            return Err(CassieError::Storage(
                "vector backfill generation changed; refusing to overwrite newer data".to_string(),
            ));
        }
        let mut report = DocumentWriteBatchReport::default();
        if applied {
            let schema = self.row_schema(&pending.vector_index.collection)?;
            for row in &rows {
                let stored = self
                    .get_document(&pending.vector_index.collection, &row.id)?
                    .ok_or_else(|| {
                        CassieError::Storage(
                            "vector backfill row missing; refusing publication".to_string(),
                        )
                    })?;
                if super::encode_row(&schema, &stored.payload)?
                    != super::encode_row(&schema, &row.payload)?
                {
                    return Err(CassieError::Storage(
                        "vector backfill payload changed; refusing publication".to_string(),
                    ));
                }
            }
        } else if !rows.is_empty() {
            let mut options = DocumentWriteBatchOptions::buffered(self.write_options_buffered());
            options.publication_marker =
                Some((marker.clone(), pending.publication_id.as_bytes().to_vec()));
            options.record_rollup_maintenance_debt = pending.record_rollup_maintenance_debt;
            options.record_materialized_projection_maintenance_debt =
                pending.record_materialized_projection_maintenance_debt;
            report = self.apply_document_write_batch_with_options(
                &pending.vector_index.collection,
                rows.into_iter()
                    .map(|row| DocumentWriteOp::Put {
                        id: row.id,
                        payload: row.payload,
                    })
                    .collect(),
                &options,
            )?;
        }
        // Once the rows hold their embeddings, nothing that ends the statement
        // may keep the index from them.
        let _committed =
            (pending.row_count > 0).then(super::NativePublicationControlScope::terminal_completion);
        let index = self.prepare_vector_index_sidecars(pending.vector_index.clone())?;
        #[cfg(any(test, feature = "storage-test-hooks"))]
        super::index_publication::build_observation::after_build()?;
        self.commit_vector_publication_metadata(publication, &index)?;
        let _ = self
            .delete_vector_backfill_rows(&pending.vector_index.collection, &pending.publication_id);
        let _ = self.delete_vector_backfill_marker(&index.collection, marker);
        Ok(report)
    }

    fn commit_vector_publication_metadata(
        &self,
        publication: &PendingIndexPublication,
        index: &VectorIndexRecord,
    ) -> Result<(), CassieError> {
        let pending = publication
            .vector_backfill
            .as_ref()
            .ok_or_else(|| CassieError::Parse("missing vector backfill publication".to_string()))?;
        let mut tx = self.begin_data_rw_tx_for(&publication.index.collection)?;
        tx.put(
            Self::vector_index_key(&index.collection, &index.field),
            serde_json::to_vec(&index).map_err(parse_error)?,
            None,
        )
        .map_err(CassieError::from)?;
        if pending.publish_sql_index {
            tx.put(
                Self::index_key(&publication.index.collection, &publication.index.name),
                serde_json::to_vec(&publication.index).map_err(parse_error)?,
                None,
            )
            .map_err(CassieError::from)?;
        }
        tx.delete(Self::index_publication_key(
            &publication.index.collection,
            &publication.index.name,
        ))
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    pub(super) fn discard_vector_backfill_staging(
        &self,
        collection: &str,
        pending: &PendingVectorBackfill,
    ) -> Result<(), CassieError> {
        self.delete_vector_backfill_rows(collection, &pending.publication_id)?;
        self.delete_vector_backfill_marker(
            collection,
            key_encoding::vector_backfill_applied_key(&pending.publication_id),
        )
    }

    fn delete_vector_backfill_marker(
        &self,
        collection: &str,
        marker: Vec<u8>,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        tx.delete(marker).map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    fn load_vector_backfill_rows(
        &self,
        pending: &PendingVectorBackfill,
    ) -> Result<Vec<BackfillRow>, CassieError> {
        let tx = self.begin_data_readonly_tx_for(&pending.vector_index.collection)?;
        let entries = collect_scan(
            tx.scan(&Query::new().prefix(
                key_encoding::vector_backfill_row_prefix(Some(&pending.publication_id)).into(),
            ))
            .map_err(CassieError::from)?,
        )?;
        if entries.len() != pending.row_count {
            return Err(CassieError::Parse(
                "vector backfill staged row count mismatch".to_string(),
            ));
        }
        let mut digest = Sha256::new();
        let mut ids = HashSet::new();
        let mut rows = Vec::with_capacity(entries.len());
        for (ordinal, (key, raw)) in entries.into_iter().enumerate() {
            if key
                != key_encoding::vector_backfill_row_key(
                    &pending.publication_id,
                    u64::try_from(ordinal).map_err(parse_error)?,
                )
            {
                return Err(CassieError::Parse(
                    "vector backfill staged ordinal mismatch".to_string(),
                ));
            }
            digest.update(u64::try_from(raw.len()).map_err(parse_error)?.to_be_bytes());
            digest.update(&raw);
            let row: BackfillRow = serde_json::from_slice(&raw).map_err(parse_error)?;
            if !ids.insert(row.id.clone()) {
                return Err(CassieError::Parse(
                    "duplicate vector backfill row identity".to_string(),
                ));
            }
            rows.push(row);
        }
        if digest.finalize().as_slice() != pending.row_digest {
            return Err(CassieError::Parse(
                "vector backfill staged digest mismatch".to_string(),
            ));
        }
        Ok(rows)
    }

    fn delete_vector_backfill_rows(
        &self,
        collection: &str,
        publication_id: &str,
    ) -> Result<(), CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let rows = collect_scan(
            tx.scan(
                &Query::new()
                    .prefix(key_encoding::vector_backfill_row_prefix(Some(publication_id)).into()),
            )
            .map_err(CassieError::from)?,
        )?;
        drop(tx);
        for chunk in rows.chunks(vector_batch_size()) {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for (key, _) in chunk {
                tx.delete(key.clone()).map_err(CassieError::from)?;
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
        }
        Ok(())
    }

    ///
    /// # Errors
    /// Returns an error when pending staging records or artifacts cannot be removed.
    pub fn cleanup_vector_publication_staging(&self) -> Result<(), CassieError> {
        for database in self.database_names() {
            let tx = self.begin_database_readonly_tx(&database)?;
            let pending = collect_scan(
                tx.scan(&Query::new().prefix(Self::index_publication_prefix().into()))
                    .map_err(CassieError::from)?,
            )?;
            let ids = pending
                .into_iter()
                .map(|(_, raw)| {
                    serde_json::from_slice::<PendingIndexPublication>(&raw).map_err(parse_error)
                })
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter_map(|record| record.vector_backfill.map(|vector| vector.publication_id))
                .collect::<Vec<_>>();
            let rows = collect_scan(
                tx.scan(
                    &Query::new().prefix(key_encoding::vector_backfill_row_prefix(None).into()),
                )
                .map_err(CassieError::from)?,
            )?;
            let markers = collect_scan(
                tx.scan(
                    &Query::new().prefix(key_encoding::vector_backfill_applied_prefix().into()),
                )
                .map_err(CassieError::from)?,
            )?;
            drop(tx);

            let prefixes = ids
                .iter()
                .map(|id| key_encoding::vector_backfill_row_prefix(Some(id)))
                .collect::<Vec<_>>();
            let orphaned = rows
                .into_iter()
                .filter(|(key, _)| !prefixes.iter().any(|prefix| key.starts_with(prefix)))
                .collect::<Vec<_>>();
            for chunk in orphaned.chunks(vector_batch_size()) {
                let mut tx = self.begin_raw_database_adapter_tx(
                    &database,
                    cntryl_midge::TransactionMode::ReadWrite,
                )?;
                for (key, _) in chunk {
                    tx.delete(key.clone()).map_err(CassieError::from)?;
                }
                tx.commit(self.write_options_buffered())
                    .map_err(CassieError::from)?;
            }

            let active = ids
                .iter()
                .map(|id| key_encoding::vector_backfill_applied_key(id))
                .collect::<HashSet<_>>();
            for chunk in markers.chunks(vector_batch_size()) {
                let mut tx = self.begin_raw_database_adapter_tx(
                    &database,
                    cntryl_midge::TransactionMode::ReadWrite,
                )?;
                for (key, _) in chunk {
                    if !active.contains(key) {
                        tx.delete(key.clone()).map_err(CassieError::from)?;
                    }
                }
                tx.commit(self.write_options_buffered())
                    .map_err(CassieError::from)?;
            }
        }
        Ok(())
    }
}

fn recoverable_publication(
    publication: &PendingIndexPublication,
    error: &CassieError,
) -> CassieError {
    CassieError::Storage(format!(
        "recoverable vector index publication for '{}': {error}; preserve the journal and restart before further writes",
        publication.index.collection
    ))
}

fn parse_error(error: impl std::fmt::Display) -> CassieError {
    CassieError::Parse(error.to_string())
}

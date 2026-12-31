use std::cell::Cell;

use serde::{Deserialize, Serialize};

mod column_debt;
mod deferred_hash;
mod hash_debt;
pub(super) use column_debt::ColumnChanges;
pub(super) use hash_debt::ObservedHashDebt;

#[cfg(feature = "replay-benchmark-observation")]
use super::native_metrics::HashCommitStage;
use super::transactions::{ExpectedStorageValue, HashStageTransaction};
use super::verification::{BufferedHashFinish, HashDebtCleanup, HashRefreshError};

use super::{
    check_column_batch_maintenance_failure_point, check_projection_hash_maintenance_failure_point,
    collect_scan, AdapterCommitError, AdapterTransaction, CassieError, Midge, Query,
};

pub(super) const COLUMN_BATCH_ARTIFACT: &str = "column_batch";
pub(super) const PROJECTION_HASH_ARTIFACT: &str = "projection_hash";
pub(crate) const ROLLUP_ARTIFACT: &str = "rollup";
pub(crate) const MATERIALIZED_PROJECTION_ARTIFACT: &str = "materialized_projection";
const FULLTEXT_ARTIFACT_PREFIX: &str = "fulltext:";
const VECTOR_ARTIFACT_PREFIX: &str = "vector:";

#[derive(Clone, Copy)]
enum HashFinish {
    Immediate,
    Acknowledged(Option<u64>),
}

thread_local! {
    static FULLTEXT_MAINTENANCE_FAILPOINT: Cell<bool> = const { Cell::new(false) };
    static MATERIALIZED_PROJECTION_DEBT_PERSISTENCE_FAILPOINT: Cell<bool> =
        const { Cell::new(false) };
}

#[doc(hidden)]
pub fn set_fulltext_maintenance_failure_point(enabled: bool) {
    FULLTEXT_MAINTENANCE_FAILPOINT.set(enabled);
}

#[doc(hidden)]
pub fn set_materialized_projection_debt_persistence_failure_point(enabled: bool) {
    MATERIALIZED_PROJECTION_DEBT_PERSISTENCE_FAILPOINT.set(enabled);
}

pub(crate) fn check_fulltext_maintenance_failure_point() -> Result<(), CassieError> {
    if FULLTEXT_MAINTENANCE_FAILPOINT.replace(false) {
        return Err(CassieError::Execution(
            "injected test failure during fulltext maintenance".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaintenanceDebt {
    pub collection: String,
    pub artifact: String,
    pub target_generation: u64,
    pub retry_count: u32,
    pub last_error: Option<String>,
}

impl MaintenanceDebt {
    fn new(collection: &str, artifact: &str, target_generation: u64) -> Self {
        Self {
            collection: collection.to_owned(),
            artifact: artifact.to_owned(),
            target_generation,
            retry_count: 0,
            last_error: None,
        }
    }

    pub(super) fn failure(
        collection: &str,
        artifact: &str,
        target_generation: u64,
        previous: Option<&[u8]>,
    ) -> Self {
        let retry_count = previous
            .and_then(|raw| serde_json::from_slice::<Self>(raw).ok())
            .filter(|debt| debt.target_generation == target_generation)
            .map_or(1, |debt| debt.retry_count.saturating_add(1));
        Self {
            collection: collection.to_owned(),
            artifact: artifact.to_owned(),
            target_generation,
            retry_count,
            last_error: Some(format!("{artifact} maintenance failed (details redacted)")),
        }
    }
}

impl Midge {
    ///
    /// # Errors
    /// Returns an error when recovery metadata is inconsistent or unreadable.
    pub fn validate_recovery_state(&self) -> Result<(), CassieError> {
        self.pending_schema_cleanups()?;
        self.list_maintenance_debt()?;
        self.validate_pending_index_publications()
    }

    pub(super) fn record_column_batch_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        Self::record_maintenance_debt_in_tx(
            tx,
            collection,
            COLUMN_BATCH_ARTIFACT,
            target_generation,
        )
    }

    /// Records what a write of rows leaves to rebuild after its commit.
    ///
    /// A buffered native write of a table that has no column index, and no
    /// column debt from before, records none. An index that is built at the same
    /// time is published only for the generation that it was built from.
    /// Returns whether only a hash marker with a trusted delta was staged.
    pub(super) fn record_row_write_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        generation: u64,
        row_delta: Option<i64>,
        changed_ids: Option<&[String]>,
        (has_column_index, commit): (bool, cntryl_midge::WriteOptions),
    ) -> Result<bool, CassieError> {
        let native_buffered =
            tx.publishes_natively() && commit.policy() == cntryl_midge::DurabilityPolicy::Buffered;
        let column_debt = Self::maintenance_debt_key(collection, COLUMN_BATCH_ARTIFACT);
        let skip_column_debt = native_buffered
            && !has_column_index
            && tx.get(&column_debt).map_err(CassieError::from)?.is_none();
        if skip_column_debt {
            // Checked with the other expected values, so that it does not make
            // Midge check every row of a large commit.
            tx.assert_expected_value(column_debt, &ExpectedStorageValue::Missing)
                .map_err(CassieError::from)?;
        } else if let (true, Some(ids)) = (has_column_index, changed_ids) {
            Self::record_column_row_changes_in_tx(tx, collection, generation, ids)?;
        } else {
            Self::record_column_batch_maintenance_debt_in_tx(tx, collection, generation)?;
        }
        if !native_buffered {
            Self::record_projection_hash_maintenance_debt_in_tx(tx, collection, generation)?;
            return Ok(false);
        }
        let trusted_hash_debt =
            Self::record_buffered_hash_debt(tx, collection, generation, row_delta)?;
        Self::remove_root_hash_in_tx(tx, collection)?;
        Ok(skip_column_debt && trusted_hash_debt)
    }

    /// The work that publishes the next hashes requires that no root is stored.
    fn remove_root_hash_in_tx(
        tx: &mut AdapterTransaction,
        collection: &str,
    ) -> Result<(), CassieError> {
        let root = Self::root_hash_key(collection);
        if tx.get(&root).map_err(CassieError::from)?.is_some() {
            tx.delete(root).map_err(CassieError::from)?;
        }
        Ok(())
    }

    pub(super) fn record_projection_hash_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        let (key, value) =
            Self::projection_hash_maintenance_debt_write(tx, collection, target_generation)?;
        tx.put(key, value, None).map_err(CassieError::from)?;
        Self::remove_root_hash_in_tx(tx, collection)
    }

    pub(super) fn column_batch_maintenance_debt_write(
        collection: &str,
        target_generation: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), CassieError> {
        Self::maintenance_debt_write(collection, COLUMN_BATCH_ARTIFACT, target_generation)
    }

    /// `tx` shows whether an earlier write still has a marker. Its rows are not
    /// in the published count, so the new marker asks for the rows to be counted.
    pub(super) fn projection_hash_maintenance_debt_write(
        tx: &AdapterTransaction,
        collection: &str,
        target_generation: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), CassieError> {
        let key = Self::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        if tx.get(&key).map_err(CassieError::from)?.is_none() {
            return Self::maintenance_debt_write(
                collection,
                PROJECTION_HASH_ARTIFACT,
                target_generation,
            );
        }
        let marker = hash_debt::encode_uncounted(collection, target_generation)?;
        Ok((key, marker))
    }

    pub(super) fn record_rollup_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        Self::record_maintenance_debt_in_tx(tx, collection, ROLLUP_ARTIFACT, target_generation)
    }

    pub(super) fn record_materialized_projection_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        Self::record_maintenance_debt_in_tx(
            tx,
            collection,
            MATERIALIZED_PROJECTION_ARTIFACT,
            target_generation,
        )
    }

    pub(super) fn record_fulltext_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        index_name: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        Self::record_maintenance_debt_in_tx(
            tx,
            collection,
            &format!("{FULLTEXT_ARTIFACT_PREFIX}{index_name}"),
            target_generation,
        )
    }

    pub(super) fn record_vector_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        field: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        Self::record_maintenance_debt_in_tx(
            tx,
            collection,
            &format!("{VECTOR_ARTIFACT_PREFIX}{field}"),
            target_generation,
        )
    }

    fn record_maintenance_debt_in_tx(
        tx: &mut crate::adapter::AdapterTransaction,
        collection: &str,
        artifact: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        let (key, value) = Self::maintenance_debt_write(collection, artifact, target_generation)?;
        tx.put(key, value, None).map_err(CassieError::from)
    }

    fn maintenance_debt_write(
        collection: &str,
        artifact: &str,
        target_generation: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), CassieError> {
        let debt = MaintenanceDebt::new(collection, artifact, target_generation);
        Ok((
            Self::maintenance_debt_key(collection, artifact),
            serde_json::to_vec(&debt).map_err(|error| CassieError::Parse(error.to_string()))?,
        ))
    }

    pub(super) fn complete_column_batch_maintenance(
        &self,
        collection: &str,
        target_generation: u64,
        changed_ids: Option<&[String]>,
    ) -> Result<(), CassieError> {
        let _source = super::commit_source::CommitSourceScope::enter(
            super::commit_source::CommitSource::ColumnMaintenance,
        );
        let result = check_column_batch_maintenance_failure_point()
            .and_then(|()| self.finish_column_batch_debt(collection, changed_ids.is_some()));
        if let Err(ref error) = result {
            if matches!(
                error,
                CassieError::Native(
                    cntryl_midge::MidgeError::OutcomeUnknown(_)
                        | cntryl_midge::MidgeError::WriteConflict(_)
                )
            ) {
                return result;
            }
            self.record_maintenance_failure(
                collection,
                COLUMN_BATCH_ARTIFACT,
                target_generation,
                error,
            )?;
        }
        result
    }

    pub(super) fn complete_projection_hash_maintenance(
        &self,
        collection: &str,
        target_generation: u64,
        row_delta: i64,
    ) -> Result<(), CassieError> {
        self.complete_projection_hash_maintenance_inner(
            collection,
            target_generation,
            row_delta,
            HashFinish::Immediate,
        )
    }

    /// Like `complete_projection_hash_maintenance`, for a confirmed native
    /// buffered commit of rows of the relation `relation_id`.
    pub(super) fn complete_acknowledged_hash_maintenance(
        &self,
        collection: &str,
        target_generation: u64,
        row_delta: i64,
        relation_id: u64,
    ) -> Result<(), CassieError> {
        self.complete_projection_hash_maintenance_inner(
            collection,
            target_generation,
            row_delta,
            HashFinish::Acknowledged(Some(relation_id)),
        )
    }

    fn complete_projection_hash_maintenance_inner(
        &self,
        collection: &str,
        target_generation: u64,
        row_delta: i64,
        origin: HashFinish,
    ) -> Result<(), CassieError> {
        let _source = super::commit_source::CommitSourceScope::enter(
            super::commit_source::CommitSource::HashMaintenance,
        );
        let native_buffered = !self.has_staged_transactional_ddl_scope()
            && self.write_options_buffered().policy() == cntryl_midge::DurabilityPolicy::Buffered;
        let replayable_relation = match origin {
            HashFinish::Immediate => None,
            HashFinish::Acknowledged(relation) => relation,
        };
        let gate = native_buffered.then(|| self.collection_write_gate(collection));
        let _guard = gate.as_ref().map(|gate| gate.lock());
        let finish = if native_buffered {
            let tx = self.begin_data_readonly_tx_for(collection)?;
            if Self::load_collection_generation_from_tx(&tx, collection)? != target_generation {
                return Ok(());
            }
            match ObservedHashDebt::read(&tx, collection, target_generation)? {
                Some(debt) => {
                    // Direct maintenance must never clear an opaque or differently owned marker.
                    if replayable_relation.is_none() && debt.owned_bytes().is_none() {
                        return Ok(());
                    }
                    let relation = match replayable_relation {
                        Some(relation) => relation,
                        None => {
                            Self::load_row_schema_from_tx(&tx, collection)?
                                .ok_or_else(|| {
                                    CassieError::CollectionNotFound(collection.to_owned())
                                })?
                                .relation_id
                        }
                    };
                    Some(BufferedHashFinish {
                        relation,
                        coalesce: replayable_relation.is_some(),
                        debt: Some(debt),
                    })
                }
                // A different finisher can have published this acknowledged
                // write, including COPY, while it was waiting to refresh.
                None if matches!(origin, HashFinish::Acknowledged(_)) => return Ok(()),
                None => None,
            }
        } else {
            None
        };
        let refresh = check_projection_hash_maintenance_failure_point()
            .map_err(HashRefreshError::from)
            .and_then(|()| {
                if finish.is_none()
                    && self.has_uncounted_hash_rows(collection, target_generation)?
                {
                    return self.refresh_projection_hashes_of_counted_rows(collection);
                }
                self.refresh_projection_hashes_after_write_inner(
                    collection,
                    row_delta,
                    finish.as_ref(),
                )
            });
        match refresh {
            Ok(HashDebtCleanup::Separate) => self.clear_maintenance_debt_inner(
                collection,
                PROJECTION_HASH_ARTIFACT,
                target_generation,
                false,
                finish
                    .as_ref()
                    .and_then(|finish| finish.debt.as_ref())
                    .and_then(ObservedHashDebt::owned_bytes),
            ),
            Ok(HashDebtCleanup::Consumed(marker)) => self.clear_maintenance_debt_inner(
                collection,
                PROJECTION_HASH_ARTIFACT,
                target_generation,
                false,
                Some(&marker),
            ),
            Ok(HashDebtCleanup::Unmatched | HashDebtCleanup::Staged) => Ok(()),
            Err(HashRefreshError::PreserveDebt(error)) => Err(error),
            Err(HashRefreshError::RecordFailure(error)) => {
                self.record_maintenance_failure(
                    collection,
                    PROJECTION_HASH_ARTIFACT,
                    target_generation,
                    &error,
                )?;
                Err(error)
            }
        }
    }

    /// Removes exactly the observed marker, whose change is counted.
    pub(in crate::adapter) fn clear_counted_hash_debt(
        &self,
        collection: &str,
        debt: &ObservedHashDebt,
    ) -> Result<(), CassieError> {
        self.clear_maintenance_debt_inner(
            collection,
            PROJECTION_HASH_ARTIFACT,
            debt.generation,
            false,
            debt.owned_bytes(),
        )
    }

    fn clear_maintenance_debt(
        &self,
        collection: &str,
        artifact: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        self.clear_maintenance_debt_inner(collection, artifact, target_generation, false, None)
    }

    /// Under the rename gates, retire just the marker covered by the completed rebuild.
    pub(super) fn rebuild_renamed_projection_hashes(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        let generation = Self::load_collection_generation_from_tx(&tx, collection)?;
        let debt = ObservedHashDebt::read(&tx, collection, generation)?;
        let Some(marker) = debt.as_ref().and_then(ObservedHashDebt::owned_bytes) else {
            drop(tx);
            return self.rebuild_projection_hashes(collection).map(drop);
        };

        // Observe and fence the marker before rebuilding. Native Midge also
        // compares its sequence, even if a replacement has identical bytes.
        for key in [
            Self::collection_generation_key(collection),
            Self::row_schema_key(collection),
        ] {
            let expected = tx.get(&key)?.map(|raw| raw.to_vec());
            tx.assert_value(key, expected)?;
        }
        let key = Self::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        tx.assert_value(key.clone(), Some(marker.to_vec()))?;
        tx.delete(key)?;
        let root = self.rebuild_hashes_beside_marker(collection)?;
        if root.built_generation != generation {
            return Err(CassieError::StorageRetryable(
                "projection generation changed while rebuilding hashes after rename".into(),
            ));
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    fn clear_maintenance_debt_inner(
        &self,
        collection: &str,
        artifact: &str,
        target_generation: u64,
        skip_absent: bool,
        expected: Option<&[u8]>,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let Some(mut tx) = self.begin_maintenance_debt_change(&collection, target_generation)?
        else {
            return Ok(());
        };
        let debt_key = Self::maintenance_debt_key(&collection, artifact);
        if let Some(expected) = expected {
            if tx.get(&debt_key).map_err(CassieError::from)?.as_deref() != Some(expected) {
                return Ok(());
            }
            tx.assert_value(debt_key.clone(), Some(expected.to_vec()))
                .map_err(CassieError::from)?;
        }
        if skip_absent && tx.get(&debt_key).map_err(CassieError::from)?.is_none() {
            #[cfg(test)]
            tests::pause_after_debt_read();
            #[cfg(feature = "replay-benchmark-observation")]
            if artifact == ROLLUP_ARTIFACT {
                super::native_metrics::observe_empty_rollup_cleanup_skip();
            }
            return Ok(());
        }
        #[cfg(test)]
        tests::pause_after_debt_read();
        let mut tx = tx.with_hash_stage(
            #[cfg(feature = "replay-benchmark-observation")]
            self,
            #[cfg(feature = "replay-benchmark-observation")]
            (artifact == PROJECTION_HASH_ARTIFACT).then_some(HashCommitStage::DebtClear),
        );
        tx.delete(debt_key).map_err(CassieError::from)?;
        self.commit_maintenance_debt_change(tx, &collection, target_generation)
    }

    /// Records column batches that are unusable until a later rebuild.
    pub(super) fn record_column_batch_failure(
        &self,
        collection: &str,
        target_generation: u64,
        error: &CassieError,
    ) -> Result<(), CassieError> {
        self.record_maintenance_failure(collection, COLUMN_BATCH_ARTIFACT, target_generation, error)
    }

    fn record_maintenance_failure(
        &self,
        collection: &str,
        artifact: &str,
        target_generation: u64,
        _error: &CassieError,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let Some(tx) = self.begin_maintenance_debt_change(&collection, target_generation)? else {
            return Ok(());
        };
        let key = Self::maintenance_debt_key(&collection, artifact);
        let previous = tx.get(&key).map_err(CassieError::from)?;
        let debt = MaintenanceDebt::failure(
            &collection,
            artifact,
            target_generation,
            previous.as_deref(),
        );
        #[cfg(test)]
        tests::pause_after_debt_read();
        let mut tx = tx.with_hash_stage(
            #[cfg(feature = "replay-benchmark-observation")]
            self,
            #[cfg(feature = "replay-benchmark-observation")]
            (artifact == PROJECTION_HASH_ARTIFACT).then_some(HashCommitStage::DebtFailure),
        );
        let encoded = if artifact == COLUMN_BATCH_ARTIFACT {
            column_debt::encode_failure(debt, previous.as_deref())?
        } else {
            hash_debt::encode_failure(debt, previous.as_deref())?
        };
        let Some(encoded) = encoded else {
            return Ok(());
        };
        tx.put(key, encoded, None).map_err(CassieError::from)?;
        if artifact == MATERIALIZED_PROJECTION_ARTIFACT
            && MATERIALIZED_PROJECTION_DEBT_PERSISTENCE_FAILPOINT.replace(false)
        {
            return Err(CassieError::Execution(
                "injected materialized projection debt persistence failure".to_string(),
            ));
        }
        self.commit_maintenance_debt_change(tx, &collection, target_generation)
    }

    fn begin_maintenance_debt_change(
        &self,
        collection: &str,
        target_generation: u64,
    ) -> Result<Option<AdapterTransaction>, CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        let generation_key = Self::collection_generation_key(collection);
        let raw_generation = tx.get(&generation_key).map_err(CassieError::from)?;
        let generation = match raw_generation.as_deref() {
            None => 0,
            Some(raw) => {
                let bytes: [u8; 8] = raw.try_into().map_err(|_| {
                    CassieError::Parse("invalid persisted collection generation".to_string())
                })?;
                u64::from_be_bytes(bytes)
            }
        };
        if generation != target_generation {
            return Ok(None);
        }

        // The generation is a read-only dependency of this write. Conflicts on
        // the debt key alone cannot detect a newer write that leaves no debt.
        tx.assert_value(generation_key, raw_generation.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        Ok(Some(tx))
    }

    fn commit_maintenance_debt_change(
        &self,
        tx: HashStageTransaction,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        match tx.commit(self.write_options_buffered()) {
            Err(AdapterCommitError::Native(cntryl_midge::MidgeError::WriteConflict(_)))
                if self.collection_generation(collection)? != target_generation =>
            {
                Ok(())
            }
            result => result.map_err(CassieError::from),
        }
    }

    ///
    /// # Errors
    /// Returns an error when rollup maintenance debt cannot be persisted.
    pub fn record_rollup_maintenance_failure(
        &self,
        collection: &str,
        target_generation: u64,
        error: &CassieError,
    ) -> Result<(), CassieError> {
        self.record_maintenance_failure(collection, ROLLUP_ARTIFACT, target_generation, error)
    }

    ///
    /// # Errors
    /// Returns an error when rollup maintenance debt cannot be removed.
    pub fn clear_rollup_maintenance_debt(
        &self,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        self.clear_maintenance_debt(collection, ROLLUP_ARTIFACT, target_generation)
    }

    /// Clears existing rollup debt, without publishing an empty cleanup when absent.
    ///
    /// This is only for a known-successful local buffered SQL commit. The
    /// absence branch omits an otherwise empty buffered publication.
    ///
    /// # Errors
    /// Returns an error when the debt cannot be read or removed.
    #[doc(hidden)]
    pub fn clear_rollup_maintenance_debt_if_present(
        &self,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        self.clear_maintenance_debt_inner(
            collection,
            ROLLUP_ARTIFACT,
            target_generation,
            true,
            None,
        )
    }

    ///
    /// # Errors
    /// Returns an error when projection maintenance debt cannot be persisted.
    pub fn record_materialized_projection_maintenance_failure(
        &self,
        collection: &str,
        target_generation: u64,
        error: &CassieError,
    ) -> Result<(), CassieError> {
        self.record_maintenance_failure(
            collection,
            MATERIALIZED_PROJECTION_ARTIFACT,
            target_generation,
            error,
        )
    }

    ///
    /// # Errors
    /// Returns an error when projection maintenance debt cannot be removed.
    pub fn clear_materialized_projection_maintenance_debt(
        &self,
        collection: &str,
        target_generation: u64,
    ) -> Result<(), CassieError> {
        self.clear_maintenance_debt(
            collection,
            MATERIALIZED_PROJECTION_ARTIFACT,
            target_generation,
        )
    }

    ///
    /// # Errors
    /// Returns an error when post-commit maintenance cannot be refreshed.
    pub fn refresh_document_maintenance_after_commit(
        &self,
        collection: &str,
        row_delta: i64,
        changed_ids: &[String],
    ) -> Result<(), CassieError> {
        self.refresh_document_maintenance_after_commit_inner(
            collection,
            row_delta,
            changed_ids,
            None,
        )
    }

    /// Finish maintenance after a confirmed local buffered SQL commit.
    ///
    /// The caller must establish that the exact owning native commit succeeded
    /// with buffered local policy and that `relation_id` was captured from that commit. This
    /// method does not authenticate those facts. Other callers must use
    /// `refresh_document_maintenance_after_commit`.
    ///
    /// # Errors
    /// Returns an error if maintenance cannot be refreshed.
    #[doc(hidden)]
    pub fn refresh_replayable_sql_maintenance_after_commit(
        &self,
        collection: &str,
        row_delta: i64,
        changed_ids: &[String],
        relation_id: u64,
    ) -> Result<(), CassieError> {
        self.refresh_document_maintenance_after_commit_inner(
            collection,
            row_delta,
            changed_ids,
            Some(relation_id),
        )
    }

    fn refresh_document_maintenance_after_commit_inner(
        &self,
        collection: &str,
        row_delta: i64,
        changed_ids: &[String],
        replayable_relation: Option<u64>,
    ) -> Result<(), CassieError> {
        let generation = self.collection_generation(collection)?;
        if self
            .collection_uses_column_store(collection)
            .unwrap_or(false)
        {
            // Pruning summaries are derived; readers verify them, so a failed
            // refresh only costs skipped segments, never correctness.
            let _ = self.refresh_column_store_summaries(collection, Some(changed_ids));
        }
        let column_batches =
            self.complete_column_batch_maintenance(collection, generation, Some(changed_ids));
        let projection_hashes = self.complete_projection_hash_maintenance_inner(
            collection,
            generation,
            row_delta,
            HashFinish::Acknowledged(replayable_relation),
        );
        column_batches.and(projection_hashes)
    }

    ///
    /// # Errors
    /// Returns an error when maintenance records cannot be read or decoded.
    pub fn list_maintenance_debt(&self) -> Result<Vec<MaintenanceDebt>, CassieError> {
        let mut debts = Vec::new();
        for database in self.list_databases()? {
            let tx = self.database_tx(&database.name, cntryl_midge::TransactionMode::ReadOnly)?;
            let entries = collect_scan(
                tx.scan(&Query::new().prefix(Self::maintenance_debt_prefix().into()))
                    .map_err(CassieError::from)?,
            )?;
            for (_key, raw) in entries {
                let debt = serde_json::from_slice::<MaintenanceDebt>(&raw).map_err(|error| {
                    CassieError::Parse(format!("invalid maintenance debt: {error}"))
                })?;
                debts.push(debt);
            }
        }
        Ok(debts)
    }

    ///
    /// # Errors
    /// Returns an error when the selected maintenance record cannot be read or decoded.
    pub fn maintenance_debt_for(
        &self,
        collection: &str,
        artifact: &str,
    ) -> Result<Option<MaintenanceDebt>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let Some(raw) = tx
            .get(&Self::maintenance_debt_key(&collection, artifact))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|error| CassieError::Parse(format!("invalid maintenance debt: {error}")))
    }

    /// Retries persisted rebuildable-artifact work before catalog hydration.
    ///
    /// # Errors
    ///
    /// Returns an error when maintenance debt cannot be read or its collection generation cannot
    /// be loaded. Individual rebuild failures remain durable debt for a later retry.
    pub fn retry_maintenance_debt(&self) -> Result<(), CassieError> {
        let mut debts = Vec::new();
        for database in self.list_databases()? {
            let tx = self.database_tx(&database.name, cntryl_midge::TransactionMode::ReadOnly)?;
            let entries = collect_scan(
                tx.scan(&Query::new().prefix(Self::maintenance_debt_prefix().into()))
                    .map_err(CassieError::from)?,
            )?;
            debts.extend(
                entries
                    .into_iter()
                    .filter_map(|(_, raw)| serde_json::from_slice::<MaintenanceDebt>(&raw).ok()),
            );
        }
        for debt in debts {
            if debt.artifact == COLUMN_BATCH_ARTIFACT {
                let generation = self.collection_generation(&debt.collection)?;
                let _ = self.complete_column_batch_maintenance(&debt.collection, generation, None);
            } else if debt.artifact == PROJECTION_HASH_ARTIFACT {
                let generation = self.collection_generation(&debt.collection)?;
                if self.rebuild_projection_hashes(&debt.collection).is_ok() {
                    let _ = self.clear_maintenance_debt(
                        &debt.collection,
                        PROJECTION_HASH_ARTIFACT,
                        generation,
                    );
                }
            } else if let Some(field) = debt.artifact.strip_prefix(VECTOR_ARTIFACT_PREFIX) {
                let generation = self.collection_generation(&debt.collection)?;
                self.repair_vector_maintenance_debt(&debt.collection, field, generation);
            } else if let Some(index_name) = debt.artifact.strip_prefix(FULLTEXT_ARTIFACT_PREFIX) {
                let generation = self.collection_generation(&debt.collection)?;
                let index = self.list_indexes()?.into_iter().find(|index| {
                    index.collection == debt.collection
                        && index.name == index_name
                        && index.kind == crate::catalog::IndexKind::FullText
                });
                if let Some(index) = index {
                    self.repair_fulltext_maintenance_debt(&debt.collection, &index, generation);
                }
            }
        }
        Ok(())
    }

    /// Rebuilds the HNSW index of `field` recorded as maintenance debt against
    /// `generation` of `collection`, and clears the debt when the rebuild
    /// succeeds. A failed rebuild leaves the debt for the next retry, and
    /// readers keep the labelled exact fallback meanwhile.
    pub(super) fn repair_vector_maintenance_debt(
        &self,
        collection: &str,
        field: &str,
        generation: u64,
    ) {
        if self
            .rebuild_hnsw_index_for_repair(collection, field)
            .is_ok()
        {
            self.clear_vector_maintenance_debt(collection, field, generation);
        }
    }

    pub(super) fn clear_vector_maintenance_debt(
        &self,
        collection: &str,
        field: &str,
        generation: u64,
    ) {
        let artifact = format!("{VECTOR_ARTIFACT_PREFIX}{field}");
        let _ = self.clear_maintenance_debt(collection, &artifact, generation);
    }

    /// Rebuilds a full-text index recorded as maintenance debt against
    /// `generation` of `collection`, and clears the debt when the rebuild
    /// succeeds. A failed rebuild leaves the debt for the next retry, and
    /// readers keep the labelled exact fallback meanwhile.
    pub(super) fn repair_fulltext_maintenance_debt(
        &self,
        collection: &str,
        index: &crate::catalog::IndexMeta,
        generation: u64,
    ) {
        if matches!(self.rebuild_fulltext_index_for_index(index), Ok(true)) {
            let _ = self.clear_maintenance_debt(
                collection,
                &format!("{FULLTEXT_ARTIFACT_PREFIX}{}", index.name),
                generation,
            );
        }
    }

    #[doc(hidden)]
    pub fn has_column_batch_maintenance_debt(&self, collection: &str) -> Result<bool, CassieError> {
        self.has_maintenance_debt(collection, COLUMN_BATCH_ARTIFACT)
    }

    pub(super) fn column_batch_debt_in_snapshot(
        tx: &AdapterTransaction,
        collection: &str,
    ) -> Result<bool, CassieError> {
        tx.get(&Self::maintenance_debt_key(
            collection,
            COLUMN_BATCH_ARTIFACT,
        ))
        .map(|debt| debt.is_some())
        .map_err(CassieError::from)
    }

    #[doc(hidden)]
    pub fn has_projection_hash_maintenance_debt(
        &self,
        collection: &str,
    ) -> Result<bool, CassieError> {
        self.has_maintenance_debt(collection, PROJECTION_HASH_ARTIFACT)
    }

    #[doc(hidden)]
    pub fn has_rollup_maintenance_debt(&self, collection: &str) -> Result<bool, CassieError> {
        self.has_maintenance_debt(collection, ROLLUP_ARTIFACT)
    }

    #[doc(hidden)]
    pub fn has_materialized_projection_maintenance_debt(
        &self,
        collection: &str,
    ) -> Result<bool, CassieError> {
        self.has_maintenance_debt(collection, MATERIALIZED_PROJECTION_ARTIFACT)
    }

    #[doc(hidden)]
    pub fn has_vector_maintenance_debt(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<bool, CassieError> {
        self.has_maintenance_debt(collection, &format!("{VECTOR_ARTIFACT_PREFIX}{field}"))
    }

    #[doc(hidden)]
    pub fn has_fulltext_maintenance_debt(
        &self,
        collection: &str,
        index_name: &str,
    ) -> Result<bool, CassieError> {
        self.has_maintenance_debt(
            collection,
            &format!("{FULLTEXT_ARTIFACT_PREFIX}{index_name}"),
        )
    }

    fn has_maintenance_debt(&self, collection: &str, artifact: &str) -> Result<bool, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        tx.get(&Self::maintenance_debt_key(&collection, artifact))
            .map(|debt| debt.is_some())
            .map_err(CassieError::from)
    }
}

#[cfg(test)]
mod tests;

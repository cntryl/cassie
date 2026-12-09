//! Hash metadata shared by eager publication paths.

#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitStage;

use super::{
    hash_algorithm_metadata, BufferedSqlHashFinish, CassieError, HashDebtCleanup, HashRefreshError,
    Midge, ProjectionMeta, RangeHashRecord, RootHashRecord, RowHashRecord,
};

#[cfg(feature = "storage-test-hooks")]
thread_local! {
    static REPLAYABLE_PUBLICATION_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

impl Midge {
    /// Installs a one-shot test hook at the final replayable hash publication.
    #[cfg(feature = "storage-test-hooks")]
    #[doc(hidden)]
    pub fn set_replayable_hash_publication_hook_for_test(&self, hook: Box<dyn FnOnce()>) {
        REPLAYABLE_PUBLICATION_HOOK.with(|slot| slot.replace(Some(hook)));
    }

    pub(super) fn update_projection_hash_metadata(
        &self,
        collection: &str,
        rows: &[RowHashRecord],
        ranges: &[RangeHashRecord],
        root: &RootHashRecord,
    ) -> Result<(), CassieError> {
        let mut metadata = self.projection_metadata(collection)?.unwrap_or_else(|| {
            ProjectionMeta::new(
                collection,
                u32::try_from(root.schema_epoch).unwrap_or(u32::MAX),
            )
        });
        Self::populate_projection_hash_metadata(&mut metadata, rows, ranges, root);
        #[cfg(feature = "replay-benchmark-observation")]
        {
            self.put_projection_metadata_for_hash_stage(&metadata, HashCommitStage::LegacyMetadata)
        }
        #[cfg(not(feature = "replay-benchmark-observation"))]
        {
            self.put_projection_metadata(&metadata)
        }
    }

    fn populate_projection_hash_metadata(
        metadata: &mut ProjectionMeta,
        rows: &[RowHashRecord],
        ranges: &[RangeHashRecord],
        root: &RootHashRecord,
    ) {
        let state = root.state.as_projection_state();
        let computed_ms = Some(root.computed_ms);
        metadata.hashes = crate::catalog::ProjectionHashMeta {
            algorithm: hash_algorithm_metadata(),
            rows: crate::catalog::ProjectionHashCoverageMeta {
                state: if rows.is_empty() {
                    crate::catalog::ProjectionVerificationState::Empty
                } else {
                    state.clone()
                },
                row_count: rows.len() as u64,
                range_count: 0,
                source_checkpoint: metadata.source_checkpoint.clone(),
                projection_version_id: metadata.active_version.clone(),
                last_computed_ms: computed_ms,
                digest: None,
                last_error: None,
            },
            ranges: crate::catalog::ProjectionHashCoverageMeta {
                state: if ranges.is_empty() {
                    crate::catalog::ProjectionVerificationState::Empty
                } else {
                    state.clone()
                },
                row_count: rows.len() as u64,
                range_count: ranges.len() as u64,
                source_checkpoint: metadata.source_checkpoint.clone(),
                projection_version_id: metadata.active_version.clone(),
                last_computed_ms: computed_ms,
                digest: None,
                last_error: None,
            },
            root: crate::catalog::ProjectionHashCoverageMeta {
                state,
                row_count: root.row_count,
                range_count: root.range_count,
                source_checkpoint: metadata.source_checkpoint.clone(),
                projection_version_id: metadata.active_version.clone(),
                last_computed_ms: computed_ms,
                digest: Some(root.digest.clone()),
                last_error: None,
            },
        };
    }

    pub(super) fn publish_legacy_hash_root(
        &self,
        collection: &str,
        root: &RootHashRecord,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_hash_stage_tx(
            collection,
            #[cfg(feature = "replay-benchmark-observation")]
            HashCommitStage::LegacyRoot,
        )?;
        super::storage::write_root_hash_record_to_tx(&mut tx, root)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    pub(super) fn publish_replayable_root_and_metadata(
        &self,
        collection: &str,
        finish: BufferedSqlHashFinish,
        rows: &[RowHashRecord],
        ranges: &[RangeHashRecord],
        root: &RootHashRecord,
    ) -> Result<HashDebtCleanup, HashRefreshError> {
        let tx = self.begin_data_rw_tx_for(collection)?;
        if !tx.publishes_natively() {
            drop(tx);
            self.publish_legacy_hash_root(collection, root)?;
            self.update_projection_hash_metadata(collection, rows, ranges, root)?;
            return Ok(HashDebtCleanup::Separate);
        }
        let mut tx = tx.with_hash_stage(
            #[cfg(feature = "replay-benchmark-observation")]
            self,
            #[cfg(feature = "replay-benchmark-observation")]
            Some(HashCommitStage::Terminal),
        );
        let schema_key = Self::row_schema_key(collection);
        let schema_bytes = tx.get(&schema_key).map_err(CassieError::from)?;
        let row_schema = Self::load_row_schema_from_tx(&tx, collection)?.ok_or_else(|| {
            CassieError::Execution("projection row schema disappeared".to_owned())
        })?;
        if row_schema.relation_id != finish.relation
            || u64::from(row_schema.schema_version) != root.schema_epoch
        {
            return Err(CassieError::Execution(
                "projection relation changed before hash publication".to_owned(),
            )
            .into());
        }
        tx.assert_value(schema_key, schema_bytes.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        let generation_key = Self::collection_generation_key(collection);
        let generation = tx.get(&generation_key).map_err(CassieError::from)?;
        let expected_generation = root.built_generation.to_be_bytes();
        if generation.as_deref() != Some(expected_generation.as_slice()) {
            return Err(CassieError::Execution(
                "projection generation changed before hash publication".to_owned(),
            )
            .into());
        }
        tx.assert_value(generation_key, generation.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        let metadata_key = Self::projection_key(collection);
        let raw_metadata = tx.get(&metadata_key).map_err(CassieError::from)?;
        let mut metadata =
            Self::load_projection_metadata_from_tx(&tx, collection)?.unwrap_or_else(|| {
                ProjectionMeta::new(
                    collection,
                    u32::try_from(root.schema_epoch).unwrap_or(u32::MAX),
                )
            });
        self.require_projection_definition(&metadata)?;
        tx.assert_value(metadata_key, raw_metadata.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        let cleanup = match finish.debt_generation {
            None => HashDebtCleanup::Separate,
            Some(generation)
                if generation == root.built_generation
                    && Self::stage_eager_hash_debt_retirement(&mut tx, collection, generation)
                        .map_err(HashRefreshError::PreserveDebt)? =>
            {
                HashDebtCleanup::Staged
            }
            Some(_) => HashDebtCleanup::Unmatched,
        };
        let publish = || -> Result<(), CassieError> {
            Self::populate_projection_hash_metadata(&mut metadata, rows, ranges, root);
            super::storage::write_root_hash_record_to_tx(&mut tx, root)?;
            Self::save_projection_metadata_to_tx(&mut tx, &metadata)?;
            super::super::check_projection_metadata_persistence_failure_point()?;
            #[cfg(test)]
            super::super::verification_tests::pause_before_replayable_root_commit();
            #[cfg(feature = "storage-test-hooks")]
            REPLAYABLE_PUBLICATION_HOOK.with(|slot| {
                if let Some(hook) = slot.borrow_mut().take() {
                    hook();
                }
            });
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        };
        publish().map_err(|error| match cleanup {
            HashDebtCleanup::Unmatched => HashRefreshError::PreserveDebt(error),
            HashDebtCleanup::Staged
                if matches!(
                    error,
                    CassieError::Native(
                        cntryl_midge::MidgeError::WriteConflict(_)
                            | cntryl_midge::MidgeError::OutcomeUnknown(_)
                    ) | CassieError::RecoveryRequired(_)
                ) =>
            {
                HashRefreshError::PreserveDebt(error)
            }
            HashDebtCleanup::Separate | HashDebtCleanup::Staged => error.into(),
        })?;
        Ok(cleanup)
    }
}

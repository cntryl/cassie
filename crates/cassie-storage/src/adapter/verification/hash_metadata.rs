//! Hash metadata shared by eager publication paths.

#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitStage;

use crate::adapter::transactions::HashStageTransaction;

use super::{
    hash_algorithm_metadata, AdapterTransaction, BufferedHashFinish, CassieError, HashDebtCleanup,
    HashRefreshError, Midge, ProjectionMeta, RangeHashRecord, RootHashRecord, RowHashRecord,
};

#[cfg(feature = "storage-test-hooks")]
type StalePublicationHook = (String, bool, Box<dyn FnOnce()>);

#[cfg(feature = "storage-test-hooks")]
thread_local! {
    static REPLAYABLE_PUBLICATION_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static STALE_PUBLICATION_HOOK: std::cell::RefCell<Option<StalePublicationHook>> = const { std::cell::RefCell::new(None) };
}

fn publication_failure(cleanup: &HashDebtCleanup, error: CassieError) -> HashRefreshError {
    if matches!(cleanup, HashDebtCleanup::Unmatched)
        || matches!(
            error,
            CassieError::Native(
                cntryl_midge::MidgeError::WriteConflict(_)
                    | cntryl_midge::MidgeError::OutcomeUnknown(_)
            ) | CassieError::RecoveryRequired(_)
        )
    {
        HashRefreshError::PreserveDebt(error)
    } else {
        error.into()
    }
}

/// The stored hashes that a rebuild replaces.
#[derive(Default)]
pub(super) struct HashChanges<'a> {
    pub(super) obsolete_keys: Vec<Vec<u8>>,
    pub(super) rows: Vec<&'a RowHashRecord>,
    pub(super) ranges: Vec<&'a RangeHashRecord>,
}

impl HashChanges<'_> {
    pub(super) fn len(&self) -> usize {
        self.obsolete_keys.len() + self.rows.len() + self.ranges.len()
    }

    fn stage(&self, tx: &mut HashStageTransaction) -> Result<(), CassieError> {
        super::storage::delete_keys_from_tx(tx, &self.obsolete_keys)?;
        for record in &self.rows {
            super::storage::write_row_hash_record_to_tx(tx, record)?;
        }
        for record in &self.ranges {
            super::storage::write_range_hash_record_to_tx(tx, record)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum HashPublication<'a> {
    Eager {
        contents: (&'a [RowHashRecord], &'a [RangeHashRecord]),
        root: &'a RootHashRecord,
        changes: &'a HashChanges<'a>,
    },
    Stale {
        row_count: u64,
        retire_against_count: Option<u64>,
    },
}

impl Midge {
    /// Installs a one-shot test hook at the final replayable hash publication.
    #[cfg(feature = "storage-test-hooks")]
    #[doc(hidden)]
    pub fn set_replayable_hash_publication_hook_for_test(&self, hook: Box<dyn FnOnce()>) {
        REPLAYABLE_PUBLICATION_HOOK.with(|slot| slot.replace(Some(hook)));
    }

    /// Installs a one-shot test hook around the named stale publication.
    #[cfg(feature = "storage-test-hooks")]
    #[doc(hidden)]
    pub fn set_stale_hash_publication_hook_for_test(
        &self,
        collection: String,
        after_commit: bool,
        hook: Box<dyn FnOnce()>,
    ) {
        STALE_PUBLICATION_HOOK.with(|slot| slot.replace(Some((collection, after_commit, hook))));
    }

    /// Reads physical root presence without hiding it behind maintenance debt.
    #[cfg(feature = "storage-test-hooks")]
    #[doc(hidden)]
    /// # Errors
    /// Returns an error when the storage snapshot or root cannot be read.
    pub fn stored_hash_root_for_test(
        &self,
        collection: &str,
    ) -> Result<Option<RootHashRecord>, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        tx.get(&Self::root_hash_key(collection))
            .map_err(CassieError::from)?
            .map(|raw| {
                serde_json::from_slice(&raw).map_err(|error| CassieError::Parse(error.to_string()))
            })
            .transpose()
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

    pub(super) fn populate_projection_hash_metadata(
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

    /// Both native publication paths fence the same identity and debt. The
    /// stale path publishes only the count and consumes its pending delta.
    pub(super) fn publish_buffered_hashes(
        &self,
        collection: &str,
        finish: &BufferedHashFinish,
        publication: HashPublication<'_>,
    ) -> Result<Option<HashDebtCleanup>, HashRefreshError> {
        let tx = self.begin_data_rw_tx_for(collection)?;
        self.publish_buffered_hashes_in_tx(tx, collection, finish, publication, |_, _| {})
    }

    pub(super) fn publish_buffered_hashes_in_tx(
        &self,
        tx: AdapterTransaction,
        collection: &str,
        finish: &BufferedHashFinish,
        publication: HashPublication<'_>,
        committed: impl FnOnce(&HashDebtCleanup, ProjectionMeta),
    ) -> Result<Option<HashDebtCleanup>, HashRefreshError> {
        if !tx.publishes_natively() {
            return Ok(None);
        }
        let stale = matches!(publication, HashPublication::Stale { .. });
        let mut tx = tx.with_hash_stage(
            #[cfg(feature = "replay-benchmark-observation")]
            self,
            #[cfg(feature = "replay-benchmark-observation")]
            Some(if stale {
                HashCommitStage::StaleMetadata
            } else {
                HashCommitStage::Terminal
            }),
        );
        let (generation, schema_epoch, retire_against_count) = match publication {
            HashPublication::Eager { root, .. } => {
                (root.built_generation, Some(root.schema_epoch), None)
            }
            HashPublication::Stale {
                retire_against_count,
                ..
            } => {
                let debt = finish.debt.as_ref().ok_or_else(|| {
                    CassieError::Execution("stale publication requires hash debt".to_owned())
                })?;
                (debt.generation, None, retire_against_count)
            }
        };
        let mut metadata = self
            .fence_hash_publication(
                &mut tx,
                collection,
                finish.relation,
                generation,
                schema_epoch,
                retire_against_count,
            )
            .map_err(HashRefreshError::PreserveDebt)?;
        let keep_stale_marker = stale && retire_against_count.is_none();
        let cleanup = match &finish.debt {
            None => HashDebtCleanup::Separate,
            Some(debt) if debt.generation == generation => debt
                .stage(&mut tx, collection, keep_stale_marker, finish.coalesce)
                .map_err(HashRefreshError::PreserveDebt)?,
            Some(_) => {
                return Err(HashRefreshError::PreserveDebt(CassieError::Execution(
                    "projection generation changed before hash publication".to_owned(),
                )));
            }
        };
        let publish = || -> Result<(), CassieError> {
            match publication {
                HashPublication::Eager {
                    contents: (rows, ranges),
                    root,
                    changes,
                } => {
                    Self::populate_projection_hash_metadata(&mut metadata, rows, ranges, root);
                    changes.stage(&mut tx)?;
                    super::storage::write_root_hash_record_to_tx(&mut tx, root)?;
                }
                HashPublication::Stale { row_count, .. } => {
                    Self::populate_stale_projection_hash_metadata(&mut metadata, row_count);
                }
            }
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
            #[cfg(feature = "storage-test-hooks")]
            if stale {
                run_stale_publication_hook(collection, false);
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
            committed(&cleanup, metadata);
            #[cfg(feature = "storage-test-hooks")]
            if stale {
                run_stale_publication_hook(collection, true);
            }
            Ok(())
        };
        publish().map_err(|error| publication_failure(&cleanup, error))?;
        Ok(Some(cleanup))
    }

    fn fence_hash_publication(
        &self,
        tx: &mut HashStageTransaction,
        collection: &str,
        relation: u64,
        expected_generation: u64,
        schema_epoch: Option<u64>,
        retire_against_count: Option<u64>,
    ) -> Result<ProjectionMeta, CassieError> {
        let schema_key = Self::row_schema_key(collection);
        let schema_bytes = tx.get(&schema_key).map_err(CassieError::from)?;
        let row_schema = Self::load_row_schema_from_tx(tx, collection)?.ok_or_else(|| {
            CassieError::Execution("projection row schema disappeared".to_owned())
        })?;
        if row_schema.relation_id != relation
            || schema_epoch.is_some_and(|epoch| u64::from(row_schema.schema_version) != epoch)
        {
            return Err(CassieError::Execution(
                "projection relation changed before hash publication".to_owned(),
            ));
        }
        tx.assert_value(schema_key, schema_bytes.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        let generation_key = Self::collection_generation_key(collection);
        let generation = tx.get(&generation_key).map_err(CassieError::from)?;
        if generation.as_deref() != Some(expected_generation.to_be_bytes().as_slice()) {
            return Err(CassieError::Execution(
                "projection generation changed before hash publication".to_owned(),
            ));
        }
        tx.assert_value(generation_key, generation.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        let metadata_key = Self::projection_key(collection);
        let raw_metadata = tx.get(&metadata_key).map_err(CassieError::from)?;
        let metadata = Self::load_projection_metadata_from_tx(tx, collection)?;
        if retire_against_count.is_some_and(|expected| {
            metadata.as_ref().map(|meta| meta.hashes.rows.row_count) != Some(expected)
        }) {
            return Err(CassieError::Execution(
                "published row count changed before stale hash publication".to_owned(),
            ));
        }
        let metadata =
            metadata.unwrap_or_else(|| ProjectionMeta::new(collection, row_schema.schema_version));
        self.require_projection_definition(&metadata)?;
        tx.assert_value(metadata_key, raw_metadata.map(|raw| raw.to_vec()))
            .map_err(CassieError::from)?;
        tx.assert_value(Self::root_hash_key(collection), None)
            .map_err(CassieError::from)?;
        Ok(metadata)
    }
}

#[cfg(feature = "storage-test-hooks")]
fn run_stale_publication_hook(collection: &str, after_commit: bool) {
    let hook = STALE_PUBLICATION_HOOK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|(target, after, _)| target == collection && *after == after_commit)
        {
            slot.take().map(|(_, _, hook)| hook)
        } else {
            None
        }
    });
    if let Some(hook) = hook {
        hook();
    }
}

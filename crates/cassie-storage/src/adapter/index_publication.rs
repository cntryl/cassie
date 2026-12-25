use serde::{Deserialize, Serialize};

use super::{collect_scan, key_encoding, CassieError, IndexKind, IndexMeta, Midge, Query};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum IndexPublicationState {
    Prepared,
}

/// Who waits for a publication, which decides what a failed attempt keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PublicationCaller {
    /// A statement, which keeps nothing of an index it failed to build.
    Statement,
    /// Recovery, which removes only what no later attempt can publish.
    Recovery,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct PendingIndexPublication {
    pub(super) state: IndexPublicationState,
    pub(super) index: IndexMeta,
    pub(super) target_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) vector_backfill: Option<super::vector_publication::PendingVectorBackfill>,
}

impl Midge {
    pub(super) fn ensure_no_observed_prepared_index_publications(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let database = crate::catalog::relation_database_name(&collection)
            .unwrap_or_else(|| self.default_database.clone());
        let controls = super::NativePublicationControlScope::current_request_controls();
        if let Some(controls) = controls.as_ref() {
            controls.check_interruption()?;
        }
        let family = self.database_family(&database)?.id();
        let check = |tx: super::AdapterTransaction| -> Result<(), CassieError> {
            let mut scan = tx
                .scan(&Query::new().prefix(Self::index_publication_prefix().into()))
                .map_err(CassieError::from)?;
            if scan
                .next()
                .transpose()
                .map_err(CassieError::from)?
                .is_some()
            {
                return Err(CassieError::Transaction {
                    kind: super::TransactionErrorKind::LockNotAvailable,
                    message: format!(
                        "database '{database}' has a pending index publication; retry after the active publication finishes, or restart for sorted recovery if the journal remains"
                    ),
                });
            }
            Ok(())
        };

        // A private overlay cannot hide a durable journal. It can add a
        // pending publication of its own in this same physical family.
        check(self.begin_raw_adapter_tx(family, super::TransactionMode::ReadOnly)?)?;
        if let Some(controls) = controls.as_ref() {
            controls.check_interruption()?;
        }
        check(self.begin_adapter_tx(family, super::TransactionMode::ReadOnly)?)
    }

    pub(super) fn has_prepared_index_publication(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<bool, CassieError> {
        self.find_prepared_index_publication(collection, name, true)
    }

    pub(super) fn has_persisted_index_publication(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<bool, CassieError> {
        self.find_prepared_index_publication(collection, name, false)
    }

    pub(super) fn ensure_no_pending_table_publication(
        &self,
        collection: &str,
        include_overlay: bool,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.publication_guard_read(&collection, include_overlay)?;
        let prefix = super::key_encoding::index_publication_collection_prefix(&collection);
        let mut scan = tx
            .scan(&Query::new().prefix(prefix.into()))
            .map_err(CassieError::from)?;
        if scan
            .next()
            .transpose()
            .map_err(CassieError::from)?
            .is_some()
        {
            return Err(CassieError::Unsupported(format!(
                "pending index publication requires recovery before dropping table '{collection}'"
            )));
        }
        Ok(())
    }

    fn publication_guard_read(
        &self,
        collection: &str,
        include_overlay: bool,
    ) -> Result<super::AdapterTransaction, CassieError> {
        let database = crate::catalog::relation_database_name(collection)
            .unwrap_or_else(|| self.default_database.clone());
        if include_overlay {
            self.begin_database_adapter_tx(&database, super::TransactionMode::ReadOnly)
        } else {
            self.begin_raw_database_adapter_tx(&database, super::TransactionMode::ReadOnly)
        }
    }

    fn find_prepared_index_publication(
        &self,
        collection: &str,
        name: &str,
        include_overlay: bool,
    ) -> Result<bool, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.publication_guard_read(&collection, include_overlay)?;
        let controls = super::NativePublicationControlScope::current_request_controls();
        let request = controls.as_ref().map(super::NativeRequestControls::context);
        let scan = tx
            .scan(&Query::new().prefix(Self::index_publication_prefix().into()))
            .map_err(CassieError::from)?;
        for entry in scan {
            if let Some(controls) = request.as_ref() {
                controls.check_interruption()?;
            }
            let (_, raw) = entry.map_err(CassieError::from)?;
            let pending = super::schema_cleanup::guard_decode::decode::<PendingIndexPublication>(
                &raw,
                request.as_ref(),
                "index publication",
            )?;
            if self
                .canonical_collection_name(&pending.value.index.collection)
                .eq_ignore_ascii_case(&collection)
                && (super::schema_cleanup::guard_decode::names_match(
                    &pending.value.index.name,
                    name,
                    request.as_ref(),
                )? || super::schema_cleanup::guard_decode::names_match(
                    name,
                    &pending.value.index.name,
                    request.as_ref(),
                )?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Completes a prepared publication that an earlier, failed attempt to
    /// create this index left behind, instead of re-preparing it. The caller
    /// owns the collection's write gate. Returns whether the index for the current relation was recovered.
    ///
    /// # Errors
    ///
    /// Returns an error when a journal is malformed or its publication fails.
    pub fn recover_prepared_index_with_held_collection_gate(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<bool, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let _fresh_reads = super::NativeStatementReadScope::enter(None, None);
        let entries = {
            let tx = self.publication_guard_read(&collection, true)?;
            let scan = tx
                .scan(&Query::new().prefix(Self::index_publication_prefix().into()))
                .map_err(CassieError::from)?;
            collect_scan(scan)?
        };
        for (_, raw) in entries {
            let pending =
                serde_json::from_slice::<PendingIndexPublication>(&raw).map_err(|error| {
                    CassieError::Parse(format!("invalid index publication: {error}"))
                })?;
            if self
                .canonical_collection_name(&pending.index.collection)
                .eq_ignore_ascii_case(&collection)
                && pending.index.name.eq_ignore_ascii_case(name)
            {
                return self.recover_prepared_index_locked(pending);
            }
        }
        Ok(false)
    }

    pub(crate) fn validate_pending_index_publications(&self) -> Result<(), CassieError> {
        let entries = self.scan_database_families(&Self::index_publication_prefix())?;
        for (_key, raw) in entries {
            serde_json::from_slice::<PendingIndexPublication>(&raw).map_err(|error| {
                CassieError::Parse(format!("invalid index publication: {error}"))
            })?;
        }
        Ok(())
    }

    pub(super) fn prepare_index_publication(
        &self,
        index: &IndexMeta,
    ) -> Result<PendingIndexPublication, CassieError> {
        let pending = PendingIndexPublication {
            state: IndexPublicationState::Prepared,
            vector_backfill: None,
            index: index.clone(),
            target_generation: self.collection_generation(&index.collection)?,
        };
        self.save_pending_index_publication(&pending)?;
        Ok(pending)
    }

    /// Rebuilds prepared data-family index state and atomically publishes its schema metadata.
    ///
    /// # Errors
    ///
    /// Returns an error when a pending record cannot be read, rebuilt, or published.
    pub fn replay_pending_index_publications(&self) -> Result<(), CassieError> {
        let _fresh_reads = super::NativeStatementReadScope::enter(None, None);
        let entries = self.scan_database_families(&Self::index_publication_prefix())?;
        let mut pending = entries
            .into_iter()
            .map(|(_, raw)| {
                let publication =
                    serde_json::from_slice::<PendingIndexPublication>(&raw).map_err(|error| {
                        CassieError::Parse(format!("invalid index publication: {error}"))
                    })?;
                Ok::<_, CassieError>((publication, raw))
            })
            .collect::<Result<Vec<_>, _>>()?;
        pending.sort_by(|(left, _), (right, _)| {
            left.index
                .collection
                .cmp(&right.index.collection)
                .then_with(|| left.index.name.cmp(&right.index.name))
        });
        #[cfg(test)]
        replay_tests::after_snapshot(&pending);
        for (publication, snapshot) in pending {
            let collection = publication.index.collection.clone();
            let name = publication.index.name.clone();
            let kind = publication.index.kind;
            match self.replay_current_index_publication(publication, &snapshot) {
                Err(error) if is_deterministic_publication_failure(kind, &error) => {
                    // The failed publication already discarded its own record.
                    tracing::warn!(
                        %collection,
                        index = %name,
                        %error,
                        "discarded a pending index publication that can no longer complete"
                    );
                }
                other => other?,
            }
        }
        Ok(())
    }

    fn replay_current_index_publication(
        &self,
        publication: PendingIndexPublication,
        snapshot: &[u8],
    ) -> Result<(), CassieError> {
        let collection = publication.index.collection.clone();
        self.with_collection_write_gates(std::slice::from_ref(&collection), || {
            let tx = self.publication_guard_read(&collection, false)?;
            let key = Self::index_publication_key(&collection, &publication.index.name);
            if tx.get(&key).map_err(CassieError::from)?.as_deref() != Some(snapshot) {
                return Ok(());
            }
            drop(tx);
            self.recover_prepared_index_locked(publication).map(|_| ())
        })
    }

    fn recover_prepared_index_locked(
        &self,
        publication: PendingIndexPublication,
    ) -> Result<bool, CassieError> {
        let index = &publication.index;
        let current = self
            .collection_metadata(&index.collection)?
            .map(|table| table.storage_id);
        let owner = index.relation_id().filter(|id| *id != 0);
        if owner.is_none() || current == Some(0) {
            return Err(CassieError::Storage(format!(
                "index recovery cannot establish the relation identity for '{}.{}'. Preserve the data directory for investigation or restore a verified snapshot of the original relation",
                index.collection, index.name
            )));
        }
        if owner != current {
            if let Some(backfill) = &publication.vector_backfill {
                backfill.validate(&publication)?;
                self.discard_vector_backfill_staging(&index.collection, backfill)?;
            }
            self.discard_prepared_index_publication(&index.collection, &index.name)?;
            return Ok(false);
        }
        self.publish_prepared_index_locked(publication, PublicationCaller::Recovery)?;
        Ok(true)
    }

    /// Publishes a prepared index; the caller owns the collection's write gate.
    ///
    /// A failed attempt removes what it stored and then the journal record
    /// before the error is returned: always for a statement, whose deadline may
    /// have passed, which may be canceled or out of memory, or whose rows may
    /// not fit the index. Recovery does so only for a failure that cannot
    /// succeed later (the rows violate the new unique index, a row has no key,
    /// or the table no longer exists) and otherwise keeps the record for the
    /// next start, as a crash does.
    pub(super) fn publish_prepared_index_locked(
        &self,
        publication: PendingIndexPublication,
        caller: PublicationCaller,
    ) -> Result<(), CassieError> {
        let index = publication.index.clone();
        match self.publish_prepared_index_attempt(publication, caller) {
            Err(error)
                if caller == PublicationCaller::Statement
                    || is_deterministic_publication_failure(index.kind, &error) =>
            {
                self.discard_failed_publication(&index, &error)?;
                Err(error)
            }
            other => other,
        }
    }

    /// Neither the deadline nor the cancel request of the request that failed
    /// stops this.
    fn discard_failed_publication(
        &self,
        index: &IndexMeta,
        error: &CassieError,
    ) -> Result<(), CassieError> {
        let _cleanup = super::NativePublicationControlScope::terminal_completion();
        let _fresh_reads = super::NativeStatementReadScope::enter(None, None);
        if !matches!(error, CassieError::CollectionNotFound(_)) {
            self.delete_unpublished_index_data(index)?;
        }
        self.discard_prepared_index_publication(&index.collection, &index.name)
    }

    /// Removes what an attempt to build `index` stored. An index that was already
    /// published keeps its data. A vector index has its own publication.
    pub(super) fn delete_unpublished_index_data(
        &self,
        index: &IndexMeta,
    ) -> Result<(), CassieError> {
        if index.kind == IndexKind::Scalar {
            return self.delete_unpublished_scalar_index_data(index);
        }
        let (Some(relation_id), Some(index_id)) = (index.relation_id(), index.storage_id()) else {
            return Ok(());
        };
        let prefix = match index.kind {
            IndexKind::Column => Self::column_batch_index_prefix(relation_id, index_id),
            IndexKind::FullText => Self::fulltext_index_artifact_prefix(relation_id, index_id),
            IndexKind::TimeSeries => {
                key_encoding::time_series_index_artifact_prefix(relation_id, index_id)
            }
            IndexKind::Scalar | IndexKind::Vector | IndexKind::Hybrid => return Ok(()),
        };
        if self.get_index(&index.collection, &index.name)?.is_some() {
            return Ok(());
        }
        self.delete_data_keys_with_prefix_in_batches(&index.collection, &prefix)
    }

    pub(super) fn discard_prepared_index_publication(
        &self,
        collection: &str,
        name: &str,
    ) -> Result<(), CassieError> {
        self.commit_index_build_batch(collection, |tx| {
            tx.delete(Self::index_publication_key(collection, name))
                .map_err(CassieError::from)
        })
    }

    fn publish_prepared_index_attempt(
        &self,
        mut publication: PendingIndexPublication,
        caller: PublicationCaller,
    ) -> Result<(), CassieError> {
        self.ensure_no_pending_index_cleanup(
            &publication.index.collection,
            &publication.index.name,
        )?;
        if publication.vector_backfill.is_some() {
            self.publish_pending_vector_index(&publication)?;
            return Ok(());
        }
        loop {
            let generation = self.collection_generation(&publication.index.collection)?;
            if generation != publication.target_generation {
                publication.target_generation = generation;
                self.save_pending_index_publication(&publication)?;
            }
            if publication.index.kind == IndexKind::Column
                && self.has_column_batch_maintenance_debt(&publication.index.collection)?
            {
                self.complete_column_batch_maintenance(
                    &publication.index.collection,
                    publication.target_generation,
                    None,
                )?;
            }
            match publication.index.kind {
                IndexKind::Scalar => {
                    self.rebuild_prepared_scalar_index_for_index(&publication.index, caller)?;
                }
                IndexKind::TimeSeries => {
                    self.rebuild_prepared_time_series_index_for_index(&publication.index)?;
                }
                IndexKind::Column => {
                    self.rebuild_prepared_column_batches_for_index(&publication.index)?;
                }
                IndexKind::FullText => {
                    self.rebuild_prepared_fulltext_index_for_index(&publication.index)?;
                }
                _ => {}
            }
            #[cfg(any(test, feature = "storage-test-hooks"))]
            build_observation::after_build()?;
            if self.collection_generation(&publication.index.collection)?
                != publication.target_generation
            {
                continue;
            }
            let index = &publication.index;
            let definition =
                serde_json::to_vec(index).map_err(|error| CassieError::Parse(error.to_string()))?;
            return self.commit_index_build_batch(&index.collection, |tx| {
                tx.put(
                    Self::index_key(&index.collection, &index.name),
                    definition.clone(),
                    None,
                )
                .map_err(CassieError::from)?;
                tx.delete(Self::index_publication_key(&index.collection, &index.name))
                    .map_err(CassieError::from)
            });
        }
    }

    fn save_pending_index_publication(
        &self,
        publication: &PendingIndexPublication,
    ) -> Result<(), CassieError> {
        let index = &publication.index;
        let record = serde_json::to_vec(publication)
            .map_err(|error| CassieError::Parse(error.to_string()))?;
        self.commit_index_build_batch(&index.collection, |tx| {
            tx.put(
                Self::index_publication_key(&index.collection, &index.name),
                record.clone(),
                None,
            )
            .map_err(CassieError::from)
        })
    }
}

/// Failures that rerunning the same publication can never fix.
fn is_deterministic_publication_failure(kind: IndexKind, error: &CassieError) -> bool {
    match error {
        CassieError::UniqueViolation { .. } | CassieError::CollectionNotFound(_) => true,
        // The engine computes a key or a condition from a stored row alone. The
        // same row fails again.
        CassieError::EngineCallback(_) | CassieError::UnsupportedIndexValue(_) => {
            matches!(kind, IndexKind::Scalar)
        }
        _ => false,
    }
}

#[cfg(any(test, feature = "storage-test-hooks"))]
pub(super) mod build_observation {
    use super::CassieError;

    type Observer = Box<dyn FnOnce() -> Result<(), CassieError>>;

    thread_local! {
        static NEXT: std::cell::RefCell<Option<Observer>> = const {
            std::cell::RefCell::new(None)
        };
    }

    #[cfg(feature = "storage-test-hooks")]
    pub(super) fn observe(observer: Observer) {
        NEXT.with(|slot| {
            assert!(
                slot.borrow_mut().replace(observer).is_none(),
                "index build observers must not nest"
            );
        });
    }

    pub(in crate::adapter) fn after_build() -> Result<(), CassieError> {
        NEXT.with(|slot| slot.borrow_mut().take())
            .map_or(Ok(()), |observer| observer())
    }
}

#[cfg(feature = "storage-test-hooks")]
impl Midge {
    /// Runs `observer` on this thread when its next index build has stored its
    /// data and not yet published the index. An error fails the build there.
    ///
    /// # Panics
    /// Panics when another observer is armed on this thread.
    #[doc(hidden)]
    pub fn observe_next_index_build_for_test(
        observer: impl FnOnce() -> Result<(), CassieError> + 'static,
    ) {
        build_observation::observe(Box::new(observer));
    }
}

#[cfg(test)]
#[path = "index_publication_replay_tests.rs"]
pub(super) mod replay_tests;

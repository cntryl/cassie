use std::collections::BTreeMap;
use std::sync::Arc;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_storage::adapter::documents::RollupSourceChangeReport;
use cassie_storage::adapter::{DocumentWriteBatchOptions, DocumentWriteBatchReport};

use super::{Cassie, CassieSession, StatementMutationBatch};
use crate::executor::resolve_transaction_conflict_intents;
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "statement_mutation_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "statement_mutation_copy_tests.rs"]
mod copy_tests;

#[cfg(all(test, feature = "replay-benchmark-observation"))]
#[path = "statement_mutation_retry_policy_tests.rs"]
mod retry_policy_tests;

#[path = "statement_mutation_maintenance.rs"]
mod maintenance;
pub(super) use maintenance::DeferredRollupRefresh;

#[path = "statement_mutation/write_operations.rs"]
mod write_operations;
pub(super) use write_operations::borrow_operations;
use write_operations::WriteOperations;

/// A database name and the extra Data writes committed with a batch.
type AdditionalDataWrites = (String, Vec<(Vec<u8>, Option<Vec<u8>>)>);

struct CommittedCollection {
    collection: String,
    relation_id: u64,
    generation: Option<u64>,
    copy_source_family: Option<u32>,
    row_delta: i64,
    changed_ids: Vec<String>,
    rollup_changes: RollupSourceChangeReport,
}

pub(super) struct CommittedWriteBatch {
    changed_collections: Vec<CommittedCollection>,
    copy_finish: bool,
    replayable_local_buffered: bool,
}

impl CommittedWriteBatch {
    pub(super) fn needs_post_commit_work(&self) -> bool {
        !self.changed_collections.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HashRetirement {
    Inline,
    BufferedInline,
    Deferred,
}

#[derive(Clone, Copy)]
enum WriteGateScope<'a> {
    Unverified,
    Statement,
    Commit(&'a [String]),
}

impl Cassie {
    fn commit_empty_staged_overlay(
        &self,
        staging: &CassieSession,
        transactional_ddl: Option<(&str, &cassie_storage::adapter::StorageOverlay)>,
    ) -> Result<(), CassieError> {
        if let Some((database, overlay)) = transactional_ddl {
            self.midge.commit_storage_overlay(database, overlay)?;
        } else {
            let overlay = staging.transaction_storage_overlay_snapshot();
            if overlay.has_changes() {
                let database = staging.current_database().unwrap_or(&self.default_database);
                self.midge.commit_storage_overlay(database, &overlay)?;
                self.publish_overlay_epoch(database, &overlay);
            }
        }
        Ok(())
    }

    /// Publishes the data epoch that a committed overlay advanced: no row
    /// report carries it. The commit is acknowledged, so a failed read must
    /// not fail it.
    fn publish_overlay_epoch(
        &self,
        database: &str,
        overlay: &cassie_storage::adapter::StorageOverlay,
    ) {
        self.midge.record_truncations(overlay);
        if overlay.advances_data_epoch() {
            match self.midge.data_epoch_for_database(database) {
                Ok(epoch) => self.runtime.set_data_epoch(epoch),
                Err(_) => self.runtime.bump_data_epoch(),
            }
        }
    }

    /// A statement's metadata side effects join its working catalog stage;
    /// descriptor reads keep the caller's separately retained immutable view.
    pub(crate) fn with_statement_metadata_writer(
        &self,
        working: &CassieSession,
    ) -> Result<Self, CassieError> {
        let mut scoped = self.clone();
        scoped.metadata_write_catalog = working
            .transaction_catalog_overlay()
            .unwrap_or_else(|| self.publication_catalog.clone());
        working.attach_schema_context(&scoped)?;
        Ok(scoped)
    }

    pub(crate) fn new_statement_batch(
        &self,
        session: Option<&CassieSession>,
    ) -> Result<StatementMutationBatch, CassieError> {
        if let Some(session) = session {
            session.attach_transaction_unique_waits(Arc::clone(&self.transaction_unique_waits));
            session.fork_statement_batch()
        } else {
            CassieSession::new("root".to_string(), Some(self.default_database.clone()))
                .fork_statement_batch()
        }
    }

    pub(crate) fn publish_statement_batch(
        &self,
        original: Option<&CassieSession>,
        batch: StatementMutationBatch,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.publish_statement_batch_with_scope(
            original,
            batch,
            controls,
            WriteGateScope::Unverified,
        )
    }

    pub(crate) fn publish_row_mutation_statement_batch(
        &self,
        original: Option<&CassieSession>,
        batch: StatementMutationBatch,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.publish_statement_batch_with_scope(
            original,
            batch,
            controls,
            WriteGateScope::Statement,
        )
    }

    fn publish_statement_batch_with_scope(
        &self,
        original: Option<&CassieSession>,
        batch: StatementMutationBatch,
        controls: &QueryExecutionControls,
        scope: WriteGateScope<'_>,
    ) -> Result<(), CassieError> {
        #[cfg(any(test, feature = "transport-test-hooks"))]
        let controls = &super::publication_hooks::reach(
            self,
            super::publication_hooks::PublicationPoint::Before,
            controls,
        );
        check_publication_controls(Some(controls))?;
        super::embedding_requests::ensure_embeddings_are_ready()?;
        if batch.session().defer_foreign_keys
            && !original.is_some_and(|session| session.defer_foreign_keys)
        {
            self.validate_statement_foreign_keys(batch.session(), Some(&batch))?;
        }
        if batch.has_enclosing_transaction() {
            let original = original.ok_or_else(|| {
                CassieError::Execution(
                    "statement mutation lost its explicit transaction".to_string(),
                )
            })?;
            let publication = original.publish_statement_batch(&batch);
            drop(batch);
            return publication;
        }
        if original.is_some_and(|session| {
            session.is_transaction_active() || session.is_transaction_failed()
        }) {
            return Err(CassieError::Execution(
                "session transaction changed while statement was executing".to_string(),
            ));
        }

        let staging = batch.into_session();
        let committed = self.apply_staged_write_batches_with_data_writes(
            &staging,
            Some(controls),
            None,
            None,
            scope,
        )?;
        self.finish_staged_write_batches(committed, Some(controls));
        Ok(())
    }

    pub(crate) fn publish_statement_batch_with_data_writes(
        &self,
        batch: StatementMutationBatch,
        controls: &QueryExecutionControls,
        database: String,
        data_writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    ) -> Result<(), CassieError> {
        check_publication_controls(Some(controls))?;
        if batch.has_enclosing_transaction() {
            return Err(CassieError::Execution(
                "scheduled retention progress cannot join a SQL transaction".to_owned(),
            ));
        }
        let staging = batch.into_session();
        let committed = self.apply_staged_write_batches_with_data_writes(
            &staging,
            Some(controls),
            None,
            Some(&(database, data_writes)),
            WriteGateScope::Unverified,
        )?;
        self.finish_staged_write_batches(committed, Some(controls));
        Ok(())
    }

    // The explicit COMMIT caller owns all collection gates across publication.
    pub(super) fn apply_staged_write_batches_under_commit_gates(
        &self,
        staging: &CassieSession,
        controls: Option<&QueryExecutionControls>,
        transactional_ddl: Option<(&str, &cassie_storage::adapter::StorageOverlay)>,
        collections: &[String],
    ) -> Result<CommittedWriteBatch, CassieError> {
        let scope = if transactional_ddl.is_some() {
            WriteGateScope::Unverified
        } else {
            WriteGateScope::Commit(collections)
        };
        let committed = self.apply_staged_write_batches_with_data_writes(
            staging,
            controls,
            transactional_ddl,
            None,
            scope,
        )?;
        if let Some((database, overlay)) = transactional_ddl {
            self.publish_overlay_epoch(database, overlay);
        }
        Ok(committed)
    }

    fn apply_staged_write_batches_with_data_writes(
        &self,
        staging: &CassieSession,
        controls: Option<&QueryExecutionControls>,
        transactional_ddl: Option<(&str, &cassie_storage::adapter::StorageOverlay)>,
        additional_data: Option<&AdditionalDataWrites>,
        scope: WriteGateScope<'_>,
    ) -> Result<CommittedWriteBatch, CassieError> {
        let fallback = controls
            .is_none()
            .then(|| self.runtime.query_controls(std::time::Instant::now()));
        let request = controls
            .or(fallback.as_ref())
            .expect("query memory controls");
        let snapshot = staging.transaction_write_snapshot();
        let writes = WriteOperations::from_snapshot(snapshot.iter(), request, transactional_ddl)?;
        if writes.rows.is_empty() && additional_data.is_none() {
            check_publication_controls(controls)?;
            self.commit_empty_staged_overlay(staging, transactional_ddl)?;
            return Ok(CommittedWriteBatch {
                changed_collections: Vec::new(),
                copy_finish: false,
                replayable_local_buffered: false,
            });
        }

        let options = self.staged_document_write_options(&writes, additional_data, scope);
        check_publication_controls(controls)?;
        let initial = self
            .midge
            .apply_borrowed_document_write_batches(
                &writes.rows,
                &options,
                transactional_ddl.map(|(_, overlay)| overlay),
            )
            .map_err(CassieError::from);
        #[cfg(all(test, feature = "replay-benchmark-observation"))]
        retry_policy_tests::after_initial(self, options.commit, &initial);
        let reports = match initial {
            Ok(reports) => reports,
            Err(error @ CassieError::UniqueViolation { .. })
                if !staging.transaction_conflict_intents().is_empty() =>
            {
                if staging.is_repeatable_read_write() {
                    return Err(crate::executor::repeatable_conflict_failure(
                        self, staging, error, controls,
                    ));
                }
                #[cfg(all(test, feature = "replay-benchmark-observation"))]
                retry_policy_tests::resolver_entered();
                drop(writes);
                drop(snapshot);
                resolve_transaction_conflict_intents(self, staging, error, controls)?;
                #[cfg(all(test, feature = "replay-benchmark-observation"))]
                retry_policy_tests::resolved(self);
                let snapshot = staging.transaction_write_snapshot();
                let writes =
                    WriteOperations::from_snapshot(snapshot.iter(), request, transactional_ddl)?;
                if writes.rows.is_empty() && additional_data.is_none() {
                    if let Some((database, overlay)) = transactional_ddl {
                        check_publication_controls(controls)?;
                        self.midge.commit_storage_overlay(database, overlay)?;
                    }
                    BTreeMap::new()
                } else {
                    let retry_options =
                        self.staged_document_write_options(&writes, additional_data, scope);
                    check_publication_controls(controls)?;
                    #[cfg(all(test, feature = "replay-benchmark-observation"))]
                    retry_policy_tests::before_retry(retry_options.commit);
                    self.midge.apply_borrowed_document_write_batches(
                        &writes.rows,
                        &retry_options,
                        transactional_ddl.map(|(_, overlay)| overlay),
                    )?
                }
            }
            Err(error) => return Err(error),
        };

        let hash_retirement = self.hash_retirement_after_sql_commit(&reports);
        Ok(self.account_acknowledged_write_reports(reports, hash_retirement))
    }

    fn staged_document_write_options(
        &self,
        writes: &WriteOperations<'_>,
        additional_data: Option<&AdditionalDataWrites>,
        scope: WriteGateScope<'_>,
    ) -> DocumentWriteBatchOptions {
        let collections = writes.rows.keys().cloned().collect::<Vec<_>>();
        let mut options = if collections.is_empty() {
            DocumentWriteBatchOptions::buffered(self.midge.write_options_buffered())
        } else {
            self.document_write_options_for_collections(&collections)
        };
        if let Some((database, data_writes)) = additional_data {
            options.data_database = Some(database.clone());
            options.additional_data_writes.clone_from(data_writes);
        }
        options.refresh_after_commit = false;
        if self.projection_hash_repair.is_active()
            && match scope {
                WriteGateScope::Unverified => false,
                WriteGateScope::Statement => collections
                    .iter()
                    .all(|collection| self.held_write_gates(collection).is_some()),
                WriteGateScope::Commit(gated) => collections
                    .iter()
                    .all(|collection| gated.contains(collection)),
            }
        {
            // A successful receipt can only authorize deferral when this
            // attempt's original SQL gates also cover its cached publication.
            options.request_hash_only_post_commit();
        }
        options
    }

    fn hash_retirement_after_sql_commit(
        &self,
        reports: &BTreeMap<String, DocumentWriteBatchReport>,
    ) -> HashRetirement {
        if !Self::has_native_buffered_commit(reports) {
            return HashRetirement::Inline;
        }
        if self.projection_hash_repair.is_active()
            && reports
                .values()
                .all(|report| !report_has_changes(&report.stats) || report.hash_only_post_commit)
        {
            HashRetirement::Deferred
        } else {
            HashRetirement::BufferedInline
        }
    }

    fn has_native_buffered_commit(reports: &BTreeMap<String, DocumentWriteBatchReport>) -> bool {
        !reports.is_empty()
            && reports
                .values()
                .all(|report| !report_has_changes(&report.stats) || report.native_buffered_commit)
    }

    pub(super) fn finish_acknowledged_copy_report(
        &self,
        collection: &str,
        report: DocumentWriteBatchReport,
        controls: Option<&QueryExecutionControls>,
    ) {
        let mut committed = self.account_acknowledged_write_reports(
            BTreeMap::from([(collection.to_owned(), report)]),
            HashRetirement::Inline,
        );
        self.account_acknowledged_copy_statistics(&committed);
        committed.copy_finish = true;
        self.finish_staged_write_batches(committed, controls);
    }

    pub(super) fn finish_acknowledged_replay_report(
        &self,
        collection: &str,
        report: DocumentWriteBatchReport,
    ) {
        let hash_retirement = if report.native_buffered_commit {
            HashRetirement::BufferedInline
        } else {
            HashRetirement::Inline
        };
        let committed = self.account_acknowledged_write_reports(
            BTreeMap::from([(collection.to_owned(), report)]),
            hash_retirement,
        );
        self.finish_staged_write_batches(committed, None);
    }

    fn account_acknowledged_write_reports(
        &self,
        reports: BTreeMap<String, DocumentWriteBatchReport>,
        hash_retirement: HashRetirement,
    ) -> CommittedWriteBatch {
        let mut changed_collections = Vec::new();
        let mut latest_epoch = None;
        let mut pending_hashes = false;
        for (collection, report) in reports {
            self.runtime
                .record_projection_write_batch(collection.clone(), &report.stats);
            if report_has_changes(&report.stats) {
                if hash_retirement == HashRetirement::Deferred {
                    // The original SQL writer still owns the table gate. Do
                    // the cached work here so repair cannot delay this receipt
                    // by taking the gate before a foreground finisher.
                    self.publication_catalog
                        .mark_collection_projection_hashes_incomplete(&collection);
                    self.publication_catalog.adjust_committed_row_cardinality(
                        &collection,
                        report.collection_generation,
                        report.row_delta,
                    );
                    pending_hashes = true;
                } else {
                    changed_collections.push(CommittedCollection {
                        collection,
                        relation_id: report.relation_id,
                        generation: report.collection_generation,
                        copy_source_family: report.copy_source_family,
                        row_delta: report.row_delta,
                        changed_ids: report.changed_ids,
                        rollup_changes: report.rollup_changes,
                    });
                }
            }
            latest_epoch = latest_epoch.max(report.data_epoch);
        }
        if let Some(epoch) = latest_epoch {
            self.runtime.set_data_epoch(epoch);
        }

        if pending_hashes {
            self.projection_hash_repair.request_sweep();
        }

        CommittedWriteBatch {
            changed_collections,
            copy_finish: false,
            replayable_local_buffered: hash_retirement != HashRetirement::Inline,
        }
    }

    pub(super) fn finish_staged_write_batches(
        &self,
        committed: CommittedWriteBatch,
        controls: Option<&QueryExecutionControls>,
    ) {
        if !committed.needs_post_commit_work() {
            return;
        }
        #[cfg(feature = "replay-benchmark-observation")]
        cassie_storage::adapter::observe_pgwire_post_commit(|| {
            self.finish_staged_write_batches_inner(committed, controls);
        });
        #[cfg(not(feature = "replay-benchmark-observation"))]
        self.finish_staged_write_batches_inner(committed, controls);
    }

    fn finish_staged_write_batches_inner(
        &self,
        mut committed: CommittedWriteBatch,
        controls: Option<&QueryExecutionControls>,
    ) {
        committed
            .changed_collections
            .sort_by(|left, right| left.collection.cmp(&right.collection));
        committed
            .changed_collections
            .dedup_by(|left, right| left.collection == right.collection);
        let fallback_controls = controls
            .is_none()
            .then(|| self.runtime.query_controls(std::time::Instant::now()));
        let controls = controls
            .or(fallback_controls.as_ref())
            .expect("provided or fallback query controls");
        for collection in committed.changed_collections {
            let result = self.finish_committed_collection(
                collection,
                controls,
                committed.copy_finish,
                committed.replayable_local_buffered,
            );
            if committed.copy_finish && result.is_err() {
                self.runtime.record_cardinality_unavailable();
            }
        }
    }
}

fn check_publication_controls(
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    let Some(controls) = controls else {
        return Ok(());
    };
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

fn report_has_changes(stats: &crate::runtime::ProjectionWriteStats) -> bool {
    stats.row_puts > 0
        || stats.row_deletes > 0
        || stats.index_puts > 0
        || stats.index_deletes > 0
        || stats.metadata_puts > 0
        || stats.metadata_deletes > 0
        || stats.batch_flushes > 0
}

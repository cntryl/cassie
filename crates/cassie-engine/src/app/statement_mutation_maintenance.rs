//! Keep delayed maintenance inside its original relation's lifetime.

use cassie_storage::adapter::documents::RollupSourceChangeReport;
use cassie_storage::adapter::QueryStorageRequest;
use std::time::Duration;

use super::{Cassie, CommittedCollection, CommittedWriteBatch, HashRetirement};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

pub(in crate::app) struct DeferredRollupRefresh {
    owner: Cassie,
    source: String,
    acknowledged: (u64, Option<u64>),
    changes: RollupSourceChangeReport,
    controls: QueryExecutionControls,
    replayable_local_buffered: bool,
}

impl DeferredRollupRefresh {
    pub(in crate::app) fn finish(self) {
        let Ok(_catalog) = self.owner.lock_maintenance_catalog(&self.controls) else {
            // The acknowledged write already persisted repair debt.
            return;
        };
        self.owner.finish_rollup_refresh(
            &self.source,
            self.acknowledged,
            &self.changes,
            &self.controls,
            self.replayable_local_buffered,
        );
    }
}

impl Cassie {
    /// Counts the rows of a committed COPY for the planner, also when the work
    /// that follows the commit is canceled.
    pub(super) fn count_acknowledged_copy_rows(&self, committed: &CommittedWriteBatch) {
        // A known source commit has already published its epoch. This small
        // ownership check cannot be skipped by canceled ancillary controls.
        let _catalog = self.catalog_publication.read();
        let names = committed
            .changed_collections
            .iter()
            .map(|change| change.collection.clone())
            .collect::<Vec<_>>();
        self.midge.with_collection_write_gates(&names, || {
            for changed in &committed.changed_collections {
                match self.midge.current_row_schema_identity(&changed.collection) {
                    Ok(Some(identity)) if identity == changed.relation_id => {
                        self.catalog
                            .adjust_row_cardinality(&changed.collection, changed.row_delta);
                    }
                    Ok(_) => {}
                    Err(_) => self.runtime.record_cardinality_unavailable(),
                }
            }
        });
    }

    pub(super) fn finish_committed_collection(
        &self,
        committed: CommittedCollection,
        controls: &QueryExecutionControls,
        copy_finish: bool,
        hash_retirement: HashRetirement,
    ) -> Result<(), CassieError> {
        let replayable_local_buffered = hash_retirement != HashRetirement::Inline;
        let _catalog = self.lock_maintenance_catalog(controls)?;
        let collection = &committed.collection;
        let names = std::slice::from_ref(collection);
        // Projection freshness is fenced by the source generation. Do not
        // wait for a projection's publication gate here: a concurrent refresh
        // can be building from this source while this committed write marks it
        // stale, and waiting would make the source write part of that refresh.
        let current = self.midge.with_transaction_write_gates(
            names,
            false,
            &controls.storage_request(),
            || {
                if self.midge.current_row_schema_identity(collection)?
                    != Some(committed.relation_id)
                {
                    return Ok(false);
                }
                // Field and index statistics keep their sampled row count,
                // so readers that compare it with this count see them as stale.
                if !copy_finish {
                    self.catalog
                        .adjust_row_cardinality(collection, committed.row_delta);
                }
                // A load in batches reads the table again each time it has
                // doubled, not after each batch.
                if copy_finish && self.catalog.has_outgrown_statistics(collection) {
                    self.catalog.clear_cardinality_stats(collection);
                    if self
                        .refresh_cardinality_stats_with_controls(collection, controls)
                        .is_err()
                    {
                        self.runtime.record_cardinality_unavailable();
                    }
                }
                let maintenance = match hash_retirement {
                    HashRetirement::Deferred => self
                        .midge
                        .refresh_replayable_sql_column_maintenance_after_commit(
                            collection,
                            &committed.changed_ids,
                        ),
                    HashRetirement::BufferedInline => {
                        self.midge.refresh_replayable_sql_maintenance_after_commit(
                            collection,
                            committed.row_delta,
                            &committed.changed_ids,
                            committed.relation_id,
                        )
                    }
                    HashRetirement::Inline => self.midge.refresh_document_maintenance_after_commit(
                        collection,
                        committed.row_delta,
                        &committed.changed_ids,
                    ),
                };
                if hash_retirement != HashRetirement::Deferred && maintenance.is_ok() {
                    let _ = self.refresh_projection_metadata(collection);
                }
                let _ = crate::executor::mark_source_projections_stale_external(self, collection);
                let _ = crate::executor::sync_derived_maintenance_debt_external(self, collection);
                Ok::<_, CassieError>(true)
            },
        )?;
        if !current {
            return Ok(());
        }
        let acknowledged = (committed.relation_id, committed.generation);
        if self.rollups_for_source(collection).is_empty() {
            self.finish_rollup_refresh(
                collection,
                acknowledged,
                &committed.rollup_changes,
                controls,
                replayable_local_buffered,
            );
        } else {
            let refresh = DeferredRollupRefresh {
                owner: self.clone(),
                source: committed.collection,
                acknowledged,
                changes: committed.rollup_changes,
                controls: controls.clone(),
                replayable_local_buffered,
            };
            if let Some(refresh) = self.defer_rollup_refresh(refresh) {
                self.finish_rollup_refresh(
                    &refresh.source,
                    refresh.acknowledged,
                    &refresh.changes,
                    &refresh.controls,
                    refresh.replayable_local_buffered,
                );
            }
        }
        Ok(())
    }

    fn lock_maintenance_catalog(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<parking_lot::RecursiveRwLockReadGuard<'_, ()>, CassieError> {
        // Re-enter the publication guard if the originating statement owns it.
        loop {
            controls.check_interruption()?;
            if let Some(guard) = self
                .catalog_publication
                .try_read_for(Duration::from_millis(2))
            {
                return Ok(guard);
            }
        }
    }

    fn finish_rollup_refresh(
        &self,
        source: &str,
        acknowledged: (u64, Option<u64>),
        changes: &RollupSourceChangeReport,
        controls: &QueryExecutionControls,
        replayable_local_buffered: bool,
    ) {
        let _ = crate::executor::refresh_rollups_for_source_with_report_external(
            self,
            source,
            changes,
            Some(acknowledged),
            controls,
            replayable_local_buffered,
        );
    }
}

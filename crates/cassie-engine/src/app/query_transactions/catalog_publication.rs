//! Commit of a staged catalog and the writes of its exact database owner.

use super::{Cassie, CassieSession};
use crate::catalog::{Catalog, ControlledCatalogSnapshot, DatabaseMeta};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;
use cassie_storage::adapter::StorageOverlay;
use std::sync::Arc;

impl Cassie {
    fn rebase_ddl_catalog(
        &self,
        session: &CassieSession,
        database: &str,
        staged: &Catalog,
        collections: &[String],
        controls: &QueryExecutionControls,
    ) -> Result<Option<Arc<ControlledCatalogSnapshot>>, CassieError> {
        let live = &self.publication_catalog;
        if session.transaction_catalog_base_version() == Some(live.version()) {
            return Ok(None);
        }
        let allow_rebase = session.catalog_supports_table_rebase();
        let row_independent = session.catalog_changes_are_row_independent();
        session.with_catalog_publication_base(|base, owner, guarded_table| {
            if let (Some(base), Some(owner)) = (base, owner) {
                if live.matches_database_transaction_metadata(base, database, true, controls)? {
                    return Ok(None);
                }
                if !guarded_table
                    && ((row_independent
                        && live.can_rebase_temporary_tables(base, staged, owner, controls)?)
                        || live.can_rebase_over_row_writes(
                            base,
                            staged,
                            owner,
                            row_independent,
                            controls,
                        )?
                        || (allow_rebase
                            && live.can_rebase_table_publication(
                                base,
                                staged,
                                owner,
                                collections,
                                controls,
                            )?))
                {
                    return live.snapshot_with_delta(base, staged, controls).map(Some);
                }
            }
            Err(CassieError::Transaction {
                kind: TransactionErrorKind::SerializationFailure,
                message: "catalog changed while a transactional DDL block was active".to_owned(),
            })
        })
    }

    pub(super) fn publish_ddl_catalog<T>(
        &self,
        session: &CassieSession,
        scope: (&str, &[String]),
        staged: &Catalog,
        storage_overlay: &mut StorageOverlay,
        controls: &QueryExecutionControls,
        commit: impl FnOnce(&Catalog, &StorageOverlay) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let (expected, guarded_table) =
            session.with_catalog_publication_base(|_, owner, guarded| (owner.cloned(), guarded));
        let publish = || {
            let (database, collections) = scope;
            let rebased =
                self.rebase_ddl_catalog(session, database, staged, collections, controls)?;
            let staged = rebased
                .as_ref()
                .map_or(staged, |snapshot| snapshot.catalog());
            if rebased.is_some() {
                staged.keep_live_table_records(&self.publication_catalog, |table| {
                    storage_overlay.stores_projection_record(table)
                });
            }
            self.ensure_session_database_access(session)?;
            let _directories = rebased
                .as_ref()
                .map(|_| {
                    self.midge.rebase_transactional_ddl_directories(
                        database,
                        storage_overlay,
                        &controls.storage_request(),
                    )
                })
                .transpose()?;
            self.midge.rebase_staged_changes_over_hash_repair(
                database,
                storage_overlay,
                &controls.storage_request(),
            )?;
            for view in self.midge.carry_stale_marks_to_staged_views(
                database,
                storage_overlay,
                &controls.storage_request(),
            )? {
                staged.register_projection_metadata(view);
            }
            self.refresh_ddl_sequence_cursors(staged, storage_overlay, controls)?;
            let removed_grants = if guarded_table {
                Vec::new()
            } else {
                self.role_grant_targets_removed_by_transaction(
                    staged,
                    expected
                        .as_ref()
                        .map(|owner| owner.physical_family.as_str()),
                )
            };
            let committed = commit(staged, storage_overlay)?;
            self.install_ddl_catalog(staged, expected.as_ref(), guarded_table);
            self.cleanup_committed_role_grants(removed_grants);
            Ok(committed)
        };
        if let Some(owner) = &expected {
            self.midge.with_expected_database_publication(
                owner,
                &controls.storage_request(),
                publish,
            )
        } else {
            publish()
        }
    }

    fn refresh_ddl_sequence_cursors(
        &self,
        staged: &Catalog,
        storage_overlay: &StorageOverlay,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let request = controls.storage_request();
        let (sequences, _directory) = storage_overlay
            .prepare_sequence_cursor_metadata(&request)?
            .into_parts();
        for (sequence, _scratch) in sequences {
            staged.register_sequence(sequence);
        }
        let staged_ids = storage_overlay.staged_sequence_object_ids(&request)?;
        staged.refresh_published_sequence_cursors(&self.publication_catalog, &staged_ids);
        Ok(())
    }

    fn install_ddl_catalog(
        &self,
        staged: &Catalog,
        owner: Option<&DatabaseMeta>,
        guarded_table: bool,
    ) {
        match owner {
            Some(owner) if guarded_table => self
                .publication_catalog
                .publish_guarded_table_snapshot(staged, owner),
            Some(owner) => self
                .publication_catalog
                .publish_database_transaction_snapshot(staged, owner),
            None => self
                .publication_catalog
                .publish_transaction_snapshot(staged),
        }
    }
}

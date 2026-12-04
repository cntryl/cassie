//! Commit of a staged catalog and the writes of its exact database owner.

use super::{Cassie, CassieError, CassieSession, TransactionErrorKind};
use crate::catalog::{Catalog, DatabaseMeta};
use crate::midge::adapter::StorageOverlay;
use crate::runtime::QueryExecutionControls;

impl Cassie {
    fn ensure_commit_catalog_current(
        &self,
        session: &CassieSession,
        database: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if session.transaction_catalog_base_version() == Some(self.publication_catalog.version()) {
            return Ok(());
        }
        let current = session.with_catalog_publication_base(|base, _, _| {
            base.map_or(Ok(false), |base| {
                self.publication_catalog
                    .matches_database_transaction_metadata(base, database, true, controls)
            })
        })?;
        if current {
            return Ok(());
        }
        Err(CassieError::Transaction {
            kind: TransactionErrorKind::SerializationFailure,
            message: "catalog changed while a transactional DDL block was active".to_owned(),
        })
    }

    pub(super) fn publish_ddl_catalog<T>(
        &self,
        session: &CassieSession,
        database: &str,
        staged: &Catalog,
        storage_overlay: &StorageOverlay,
        controls: &QueryExecutionControls,
        commit: impl FnOnce(&Catalog) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let (expected, guarded_table) =
            session.with_catalog_publication_base(|_, owner, guarded| (owner.cloned(), guarded));
        let publish = || {
            self.ensure_commit_catalog_current(session, database, controls)?;
            self.ensure_session_database_access(session)?;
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
            let committed = commit(staged)?;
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

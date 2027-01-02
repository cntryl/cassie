//! Current descriptor ownership around a repeatable-write commit attempt.

use cassie_storage::adapter::QueryStorageRequest;
use std::time::Duration;

use super::Cassie;
use crate::app::table_alteration::CommitPermit;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

pub(super) enum CatalogCommitGuard<'a> {
    /// Readers share the catalog with an `ALTER TABLE` that publishes as it
    /// runs, so they also exclude its half-published state.
    Read(
        parking_lot::RecursiveRwLockReadGuard<'a, ()>,
        CommitPermit<'a>,
    ),
    Write(parking_lot::RecursiveRwLockWriteGuard<'a, ()>),
}

impl CatalogCommitGuard<'_> {
    pub(super) fn retire(self) {
        match self {
            Self::Read(catalog, commit) => {
                drop(commit);
                drop(catalog);
            }
            Self::Write(guard) => drop(guard),
        }
    }
}

impl Cassie {
    pub(super) fn acquire_commit_catalog_guard<'a>(
        &'a self,
        write: bool,
        read: bool,
        held: Option<parking_lot::RecursiveRwLockWriteGuard<'a, ()>>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<CatalogCommitGuard<'a>>, CassieError> {
        if let Some(held) = held {
            return Ok(Some(CatalogCommitGuard::Write(held)));
        }
        if !write && !read {
            return Ok(None);
        }
        // New statements let a commit that changes the schema pass.
        let _intent = write.then(|| self.publication_intent.announce());
        loop {
            crate::midge::adapter::PublicationControlScope::check_interruption(controls)?;
            self.check_storage_recovery_required()?;
            let guard = if write {
                self.statement_resources
                    .try_exclude_statements(Duration::from_millis(2))
                    .map(CatalogCommitGuard::Write)
            } else {
                self.catalog_publication
                    .try_read_for(Duration::from_millis(2))
                    .and_then(|catalog| {
                        let commit = self
                            .table_alteration
                            .try_commit_for(Duration::from_millis(2))?;
                        Some(CatalogCommitGuard::Read(catalog, commit))
                    })
            };
            if let Some(guard) = guard {
                crate::midge::adapter::PublicationControlScope::check_interruption(controls)?;
                return Ok(Some(guard));
            }
        }
    }

    pub(super) fn publish_transaction_rows(
        &self,
        session: &super::CassieSession,
        database: &str,
        catalog: Option<&crate::catalog::Catalog>,
        collections: &[String],
        controls: &QueryExecutionControls,
        transactional_ddl: Option<(&str, &cassie_storage::adapter::StorageOverlay)>,
    ) -> Result<crate::app::statement_mutation::CommittedWriteBatch, CassieError> {
        let repeatable_write = session.is_repeatable_read_write();
        let operation = || {
            if repeatable_write {
                match session.take_repeatable_row_fence() {
                    Some(fence) => session.validate_repeatable_row_writes(
                        fence,
                        catalog.unwrap_or(&self.publication_catalog),
                        controls,
                    )?,
                    None if !collections.is_empty() || catalog.is_some() => {
                        return Err(CassieError::Unsupported(
                            "REPEATABLE READ publication requires its retained row fence"
                                .to_owned(),
                        ));
                    }
                    None => {}
                }
            }
            if catalog.is_some() {
                self.bump_transaction_schema_epoch()?;
            }
            self.apply_staged_write_batches_under_commit_gates(
                session,
                Some(controls),
                transactional_ddl,
                collections,
            )
        };
        if repeatable_write {
            let request = controls.storage_request();
            self.midge
                .with_database_publication(database, &request, operation)
        } else {
            operation()
        }
    }
}

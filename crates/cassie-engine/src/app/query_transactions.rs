use super::{
    Cassie, CassieError, CassieSession, QueryStatement, TransactionAction, TransactionErrorKind,
    TransactionStatement,
};
use cassie_runtime::QueryResult;

#[path = "query_transactions/catalog_publication.rs"]
mod catalog_publication;
#[path = "query_transactions/repeatable_write.rs"]
mod repeatable_write;
#[path = "query_transactions/truncate.rs"]
mod truncate;

impl CassieError {
    /// `PostgreSQL` 25P02 for work attempted inside a failed transaction block.
    #[doc(hidden)]
    #[must_use]
    pub fn failed_transaction() -> Self {
        Self::Transaction {
            kind: TransactionErrorKind::FailedTransaction,
            message:
                "current transaction is aborted, commands ignored until end of transaction block"
                    .to_owned(),
        }
    }

    /// `PostgreSQL` 25P01 for a savepoint control outside a transaction block.
    pub(crate) fn savepoint_outside_transaction(command: &str) -> Self {
        Self::Transaction {
            kind: TransactionErrorKind::NoActiveTransaction,
            message: format!("{command} can only be used in transaction blocks"),
        }
    }

    /// `PostgreSQL` 3B001 for a savepoint name absent from the current block.
    pub(crate) fn missing_savepoint(name: &str) -> Self {
        Self::Transaction {
            kind: TransactionErrorKind::InvalidSavepoint,
            message: format!("savepoint \"{name}\" does not exist"),
        }
    }
}

impl Cassie {
    #[doc(hidden)]
    pub fn ensure_transaction_recovery(
        session: &CassieSession,
        parsed: &crate::sql::ast::ParsedStatement,
    ) -> Result<(), CassieError> {
        let recovery = matches!(
            &parsed.statement,
            QueryStatement::Transaction(TransactionStatement {
                action: TransactionAction::Commit
                    | TransactionAction::Rollback
                    | TransactionAction::RollbackTo { .. },
                ..
            })
        );
        if session.is_transaction_failed() && !recovery {
            return Err(CassieError::failed_transaction());
        }
        Ok(())
    }

    pub(super) fn execute_transaction_statement(
        &self,
        session: &CassieSession,
        statement: &TransactionStatement,
        controls: &crate::runtime::QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        self.execute_transaction_statement_for_operation(session, statement, controls, None)
    }

    pub(super) fn execute_transaction_statement_for_operation(
        &self,
        session: &CassieSession,
        statement: &TransactionStatement,
        controls: &crate::runtime::QueryExecutionControls,
        authority: Option<&super::FailureAuthority>,
    ) -> Result<QueryResult, CassieError> {
        // A COMMIT in progress owns the transaction until its native outcome is
        // known. Midge cannot cancel an admitted commit, so competing
        // transaction control is refused immediately instead of waiting.
        if session.is_committing_on_another_thread() {
            return Err(CassieError::Transaction {
                kind: TransactionErrorKind::InvalidState,
                message: "a COMMIT is in progress on this session; retry after it completes"
                    .to_owned(),
            });
        }
        let savepoint_control = match statement.action {
            TransactionAction::Savepoint { .. } => Some("SAVEPOINT"),
            TransactionAction::RollbackTo { .. } => Some("ROLLBACK TO SAVEPOINT"),
            TransactionAction::Release { .. } => Some("RELEASE SAVEPOINT"),
            _ => None,
        };
        if let Some(control) = savepoint_control.filter(|_| session.is_implicit_transaction()) {
            session.mark_transaction_failed();
            return Err(CassieError::savepoint_outside_transaction(control));
        }
        // PostgreSQL ends a failed block on COMMIT by rolling it back.
        if statement.chain
            && (!session.is_transaction_active() && !session.is_transaction_failed()
                || session.is_implicit_transaction())
        {
            return Err(CassieError::Transaction {
                kind: TransactionErrorKind::NoActiveTransaction,
                message: "AND CHAIN can only be used in transaction blocks".to_string(),
            });
        }
        let characteristics = statement.chain.then(|| {
            if session.is_transaction_failed() {
                (None, crate::sql::ast::TransactionModes::default())
            } else {
                session.transaction_characteristics()
            }
        });
        let failed_commit = matches!(statement.action, TransactionAction::Commit)
            && session.is_transaction_failed();
        let command = match &statement.action {
            TransactionAction::Begin => "BEGIN",
            TransactionAction::Commit if failed_commit => "ROLLBACK",
            TransactionAction::Commit => "COMMIT",
            TransactionAction::Rollback | TransactionAction::RollbackTo { .. } => "ROLLBACK",
            TransactionAction::Savepoint { .. } => "SAVEPOINT",
            TransactionAction::Release { .. } => "RELEASE",
        };
        let output: Result<QueryResult, CassieError> = (|| {
            let mut result = QueryResult::try_builder(controls)?;
            result.try_set_command(command)?;
            result.finish()
        })();
        if output.is_err()
            && matches!(statement.action, TransactionAction::Commit)
            && session.is_repeatable_read_write()
        {
            session.rollback_transaction();
        }
        let output = output?;

        match &statement.action {
            TransactionAction::Begin => {
                session.begin_transaction_with_modes_for_operation(
                    statement.isolation,
                    statement.modes,
                    authority,
                )?;
            }
            TransactionAction::Commit if failed_commit => {
                session.rollback_for_operation(authority)?;
            }
            TransactionAction::Commit => {
                self.commit_transaction_with_controls(session, controls)?;
            }
            TransactionAction::Rollback => session.rollback_for_operation(authority)?,
            TransactionAction::Savepoint { name } => session.create_savepoint(name)?,
            TransactionAction::RollbackTo { name } => {
                session.rollback_to_savepoint_for_operation(name, authority)?;
            }
            TransactionAction::Release { name } => session.release_savepoint(name)?,
        }
        if let Some((isolation, modes)) = characteristics {
            session.begin_transaction_with_modes_for_operation(isolation, modes, authority)?;
        }
        Ok(output)
    }

    #[doc(hidden)]
    pub fn commit_transaction(&self, session: &CassieSession) -> Result<(), CassieError> {
        let controls = self.runtime.query_controls(std::time::Instant::now());
        self.commit_transaction_with_controls(session, &controls)
    }

    /// # Errors
    /// Returns transaction, storage, or interruption errors before publication is confirmed.
    #[doc(hidden)]
    pub fn commit_transaction_with_controls(
        &self,
        session: &CassieSession,
        controls: &crate::runtime::QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.commit_transaction_using_catalog_guard(session, None, controls)
    }

    pub(super) fn commit_transaction_holding_catalog<'a>(
        &'a self,
        session: &CassieSession,
        publication: parking_lot::RecursiveRwLockWriteGuard<'a, ()>,
        controls: &crate::runtime::QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.commit_transaction_using_catalog_guard(session, Some(publication), controls)
    }

    fn commit_transaction_using_catalog_guard<'a>(
        &'a self,
        session: &CassieSession,
        held_publication: Option<parking_lot::RecursiveRwLockWriteGuard<'a, ()>>,
        controls: &crate::runtime::QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let authority = session
            .operation_failure_authority()
            .cloned()
            .unwrap_or_else(|| super::FailureAuthority::capture(session));
        let operation_session = session.with_operation_failure_authority(Some(&authority));
        let session = &operation_session;
        let result = self.commit_transaction_inner(session, held_publication, controls);
        // PostgreSQL ends the block when COMMIT itself fails: nothing is
        // published and the session returns to idle without a ROLLBACK.
        if result.is_err() && (session.is_transaction_active() || session.is_transaction_failed()) {
            authority.rollback_if_current(session);
        }
        result
    }

    /// Rejects COMMIT when storage needs recovery or no healthy transaction is active.
    fn ensure_commit_admissible(&self, session: &CassieSession) -> Result<(), CassieError> {
        if let Err(error) = self.check_storage_recovery_required() {
            if let Some(authority) = session.operation_failure_authority() {
                authority.rollback_if_current(session);
            }
            return Err(error);
        }
        if session.is_transaction_failed() {
            return Err(CassieError::failed_transaction());
        }
        if !session.is_transaction_active() {
            return Err(CassieError::Execution(
                "COMMIT requires an active transaction".to_string(),
            ));
        }
        Ok(())
    }

    fn commit_transaction_inner<'a>(
        &'a self,
        session: &CassieSession,
        held_publication: Option<parking_lot::RecursiveRwLockWriteGuard<'a, ()>>,
        controls: &crate::runtime::QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let _entry_read_scope = crate::midge::adapter::StatementReadScope::enter(None);
        let _entry_overlay_scope = super::SessionReadScope::enter(None);
        let _publication_controls =
            crate::midge::adapter::PublicationControlScope::enter(Some(controls));
        self.ensure_commit_admissible(session)?;
        // Freeze the writes and declared mode COMMIT is about to capture. A
        // statement fork that finishes later is rejected, not waited for.
        let mut commit_seal = session.seal_transaction_for_operation()?;
        let (mut storage_overlay, _sequence_buffers, _sequence_directory) = session
            .transaction_storage_overlay_snapshot()
            .with_sequence_cursors(&controls.storage_request())?;
        let catalog_overlay = session.transaction_catalog_overlay().filter(|catalog| {
            // A detached but untouched catalog is read authority, not a write.
            // Publishing it would overwrite unrelated newer metadata and make
            // repeated IF NOT EXISTS commands advance the global schema epoch.
            session.transaction_catalog_base_version() != Some(catalog.version())
                || storage_overlay.has_changes()
        });
        let database = session
            .current_database()
            .unwrap_or(&self.default_database)
            .to_owned();
        let repeatable_write = session.is_repeatable_read_write();
        let catalog_publication = self.acquire_commit_catalog_guard(
            catalog_overlay.is_some(),
            repeatable_write,
            held_publication,
            controls,
        )?;
        #[cfg(test)]
        output_admission_tests::cancel_before_index_guard_if_armed();
        let index_guard = crate::midge::adapter::IndexCleanupCommitGuard::capture(
            &storage_overlay,
            &controls.storage_request(),
        )
        .inspect_err(|_| session.mark_transaction_failed())?;
        let (row_collections, referential) = self.transaction_commit_write_gates(session)?;
        let gate_names = if index_guard.is_empty() {
            None
        } else {
            Some(
                index_guard
                    .gate_names(&row_collections, &controls.storage_request())
                    .inspect_err(|_| session.mark_transaction_failed())?,
            )
        };
        let collections = gate_names
            .as_ref()
            .map_or(row_collections.as_slice(), |names| names.values.as_slice());
        let truncated = truncate::TruncateFence::capture(&storage_overlay);
        let gate_collections = truncated.gate_collections(collections);
        // Release the borrowed plan before rebasing the transaction-local
        // directories. Re-read its assertions under the selected gates only
        // when this commit has staged cleanup or index metadata.
        drop(index_guard);
        let publish = || {
            truncated.validate(&self.midge)?;
            if gate_names.is_some() {
                crate::midge::adapter::IndexCleanupCommitGuard::capture(
                    &storage_overlay,
                    &controls.storage_request(),
                )?
                .validate(&self.midge, &controls.storage_request())?;
            }
            let commit =
                |catalog: Option<&crate::catalog::Catalog>,
                 overlay: Option<&crate::midge::adapter::StorageOverlay>| {
                    self.publish_transaction_rows(
                        session,
                        &database,
                        catalog,
                        collections,
                        controls,
                        overlay.map(|overlay| (database.as_str(), overlay)),
                    )
                };
            if let Some(staged) = catalog_overlay.as_ref() {
                self.publish_ddl_catalog(
                    session,
                    (&database, collections),
                    staged,
                    &mut storage_overlay,
                    controls,
                    |catalog, overlay| commit(Some(catalog), Some(overlay)),
                )
            } else {
                // A staged TRUNCATE lives only in the storage overlay. Publish
                // it in the session's database with any row writes (#1920).
                commit(None, Some(&storage_overlay).filter(|o| o.has_changes()))
            }
        };
        let committed = self
            .publish_under_commit_write_gates(
                session,
                &gate_collections,
                repeatable_write,
                referential,
                controls,
                publish,
            )
            .inspect_err(|_| session.mark_transaction_failed())?;

        commit_seal.retire_committed();
        if let Some(publication) = catalog_publication {
            publication.retire();
        }
        self.finish_staged_write_batches(committed, Some(controls));
        Ok(())
    }

    fn publish_under_commit_write_gates<T>(
        &self,
        session: &CassieSession,
        collections: &[String],
        repeatable_write: bool,
        referential: bool,
        controls: &crate::runtime::QueryExecutionControls,
        publish: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        if repeatable_write {
            self.midge.with_transaction_write_gates(
                collections,
                referential,
                &controls.storage_request(),
                || {
                    if referential {
                        self.validate_staged_foreign_keys(session)?;
                        self.validate_staged_parent_references(session)?;
                    }
                    publish()
                },
            )
        } else if referential {
            self.midge.with_collection_write_gates(collections, || {
                self.validate_staged_foreign_keys(session)?;
                self.validate_staged_parent_references(session)?;
                publish()
            })
        } else {
            self.midge.with_collection_gates(collections, publish)
        }
    }

    fn cleanup_committed_role_grants(
        &self,
        removed_role_grant_targets: Vec<(String, Vec<crate::catalog::RoleGrantTarget>)>,
    ) {
        for (database_family, targets) in removed_role_grant_targets {
            if let Err(error) = self
                .midge
                .delete_role_object_grants_for_targets(&database_family, &targets)
            {
                self.runtime.record_storage_access("schema", true, false);
                tracing::warn!(
                    database_family,
                    target_count = targets.len(),
                    %error,
                    "committed DDL left inert role grants for startup reconciliation"
                );
            } else {
                self.runtime.record_storage_access("schema", true, true);
            }
        }
    }

    fn bump_transaction_schema_epoch(&self) -> Result<(), CassieError> {
        let schema_epoch = self
            .midge
            .bump_schema_epoch()
            .map_err(|error| CassieError::Storage(format!("bump schema epoch: {error}")))?;
        self.runtime.record_storage_access("schema", true, true);
        self.runtime.set_schema_epoch(schema_epoch);
        self.runtime.invalidate_plan_cache();
        self.runtime.invalidate_execution_result_cache();
        Ok(())
    }
}

#[cfg(test)]
#[path = "query_transactions/output_admission_tests.rs"]
mod output_admission_tests;

#[cfg(test)]
#[path = "query_transactions/repeatable_write_tests.rs"]
mod repeatable_write_tests;

#[cfg(test)]
#[path = "query_transactions/row_claim_dml_tests.rs"]
mod row_claim_dml_tests;

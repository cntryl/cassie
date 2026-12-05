//! Isolated statement mutation forks and atomic publication into the session.

use super::write_memory::{self, row_bytes, WriteMap};
use super::{
    Arc, CassieError, CassieSession, Catalog, DeferredFailure, Mutex, SessionTransactionState,
    SessionTransactionStatus, SharedTransactionWrites, StatementMutationBatch,
    StatementMutationDelta, StatementRowMutation, StorageOverlay,
};

impl CassieSession {
    pub(crate) fn fork_statement_batch(&self) -> Result<StatementMutationBatch, CassieError> {
        self.fork_statement_batch_checked(|_| Ok(()))
    }

    pub(super) fn fork_statement_batch_checked(
        &self,
        validate: impl FnOnce(&mut SessionTransactionState) -> Result<(), CassieError>,
    ) -> Result<StatementMutationBatch, CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.status == SessionTransactionStatus::Failed {
            return Err(CassieError::failed_transaction());
        }

        validate(&mut transaction)?;
        let base_transaction_active = transaction.status == SessionTransactionStatus::InTransaction;
        let working_state = self.statement_fork_state(&transaction)?;
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
        let schema_context = self.schema_context.fork_with_controls(controls.as_ref())?;
        let operation_failure_authority = self.operation_failure_authority.clone().or_else(|| {
            self.owns_transaction_lifecycle
                .then(|| super::FailureAuthority::captured_from_state(self, &transaction))
        });
        drop(transaction);
        let base_generation = working_state.generation;
        let base_rollback_epoch = working_state.rollback_epoch;
        let base_unique_owner_id = working_state.unique_owner_id;
        let base_writes = working_state.writes.clone();
        let base_conflict_intents = working_state.conflict_intents.clone();
        let catalog_overlay = working_state
            .catalog_overlay
            .as_ref()
            .map(Catalog::detached_transaction_snapshot);
        let catalog_base_version = working_state.catalog_base_version;
        let storage_overlay = working_state.storage_overlay.lock().clone();
        let private_outputs = working_state.private_outputs.clone();
        let session = Self {
            statement_text: self.statement_text.clone(),
            operation_failure_authority,
            user: self.user.clone(),
            database: self.database.clone(),
            access: self.access,
            aws_iam_authority: self.aws_iam_authority.clone(),
            external_role: self.external_role.clone(),
            schema_context,
            search_path: Arc::new(Mutex::new(self.search_path())),
            settings: Arc::new(Mutex::new(self.settings.lock().clone())),
            backend_pid: Arc::clone(&self.backend_pid),
            sequence_values: Arc::clone(&self.sequence_values),
            publication_fence: Arc::clone(&self.publication_fence),
            transaction: Arc::new(Mutex::new(working_state)),
            transaction_unique_waits: Arc::clone(&self.transaction_unique_waits),
            defer_unique_wait_duplicate: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            owns_transaction_lifecycle: false,
            procedure_calls: Arc::new(Mutex::new(self.procedure_calls.lock().clone())),
            random: Arc::clone(&self.random),
            session_objects: Arc::clone(&self.session_objects),
            transaction_clock: Arc::clone(&self.transaction_clock),
        };

        Ok(StatementMutationBatch {
            session,
            base_transaction_active,
            base_generation,
            base_rollback_epoch,
            base_unique_owner_id,
            base_writes,
            base_conflict_intents,
            base_catalog_overlay: catalog_overlay,
            base_catalog_base_version: catalog_base_version,
            base_storage_overlay: storage_overlay,
            base_private_outputs: private_outputs,
        })
    }

    fn statement_fork_state(
        &self,
        current: &SessionTransactionState,
    ) -> Result<SessionTransactionState, CassieError> {
        let active = current.status == SessionTransactionStatus::InTransaction;
        let mut storage_overlay = if active {
            current.storage_overlay.lock().clone()
        } else {
            StorageOverlay::default()
        };
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
        let request = controls
            .as_ref()
            .map(crate::runtime::QueryExecutionControls::storage_request);
        storage_overlay.attach_sequence_fork_lease(request.as_ref())?;
        Ok(SessionTransactionState {
            status: SessionTransactionStatus::InTransaction,
            implicit: false,
            isolation: if active { current.isolation } else { None },
            modes: if active {
                current.modes
            } else {
                crate::sql::ast::TransactionModes {
                    read_only: Some(self.default_transaction_read_only()),
                    deferrable: Some(self.default_transaction_deferrable()),
                }
            },
            has_query: active && current.has_query,
            generation: current.generation,
            rollback_epoch: current.rollback_epoch,
            repeatable_read: if active {
                current.repeatable_read.clone()
            } else {
                None
            },
            catalog_views: if active {
                current.catalog_views.clone()
            } else {
                super::catalog_overlay::TransactionCatalogViews::default()
            },
            unique_owner_id: current.unique_owner_id,
            writes: if active {
                current.writes.clone()
            } else {
                SharedTransactionWrites::default()
            },
            conflict_intents: if active {
                current.conflict_intents.clone()
            } else {
                super::ConflictIntents::default()
            },
            savepoints: Vec::new(),
            catalog_overlay: if active {
                current
                    .catalog_overlay
                    .as_ref()
                    .map(Catalog::detached_transaction_snapshot)
            } else {
                None
            },
            catalog_base_version: if active {
                current.catalog_base_version
            } else {
                None
            },
            storage_overlay: Arc::new(Mutex::new(storage_overlay)),
            private_outputs: if active {
                current.private_outputs.clone()
            } else {
                None
            },
            session_state: None,
            local_settings: Vec::new(),
            session_writes: super::setting_writes::SessionWrites::new(),
            // Forks share the authority so effects they cause stay classified.
            projection_write: Arc::clone(&current.projection_write),
            sealed_for_commit: false,
            commit_thread: None,
            deferred_failure: DeferredFailure::None,
        })
    }

    pub(crate) fn publish_statement_batch(
        &self,
        batch: &StatementMutationBatch,
    ) -> Result<(), CassieError> {
        let delta = batch.delta()?;
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.status != SessionTransactionStatus::InTransaction {
            return Err(CassieError::Execution(
                "statement mutation requires an active transaction".to_string(),
            ));
        }
        if transaction.sealed_for_commit {
            // COMMIT has frozen this transaction's writes. Nothing the fork
            // staged is durable, so it is rejected instead of drained.
            return Err(CassieError::Execution(
                "session transaction changed while statement was executing".to_owned(),
            ));
        }

        if transaction.generation != batch.base_generation
            || transaction.rollback_epoch != batch.base_rollback_epoch
        {
            return Err(CassieError::Execution(
                "session transaction changed while statement was executing".to_owned(),
            ));
        }
        Self::publish_statement_delta(&mut transaction, batch, delta)
    }

    pub(crate) fn with_unique_statement_publication<T>(
        &self,
        batch: &StatementMutationBatch,
        controls: &crate::runtime::QueryExecutionControls,
        attempt: impl FnOnce(&mut dyn FnMut() -> Result<(), CassieError>) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if !batch.matches_owner_state(&transaction) || transaction.sealed_for_commit {
            return Err(CassieError::Execution(
                "session transaction changed while DML was executing".to_owned(),
            ));
        }

        // Rollback, savepoints and commit retirement take the session lock
        // before changing key ownership. Keep admission and explicit staging
        // in the same critical section so none can observe tentative claims.
        attempt(&mut || {
            controls.check_interruption()?;
            if batch.has_enclosing_transaction() {
                Self::publish_statement_delta(&mut transaction, batch, batch.delta()?)?;
            }
            Ok(())
        })
    }

    fn publish_statement_delta(
        transaction: &mut SessionTransactionState,
        batch: &StatementMutationBatch,
        delta: StatementMutationDelta,
    ) -> Result<(), CassieError> {
        for mutation in &delta.rows {
            let current = transaction
                .writes
                .get(&mutation.collection)
                .and_then(|writes| writes.get(&mutation.id));
            let before = batch
                .base_writes
                .get(&mutation.collection)
                .and_then(|rows| rows.get(&mutation.id));
            if current != before {
                return Err(CassieError::Execution(
                    "session transaction changed while statement was executing".to_string(),
                ));
            }
        }

        let current_catalog_version = transaction.catalog_overlay.as_ref().map(Catalog::version);
        let base_catalog_version = batch.base_catalog_overlay.as_ref().map(Catalog::version);
        if current_catalog_version != base_catalog_version
            || transaction.catalog_base_version != batch.base_catalog_base_version
            || *transaction.storage_overlay.lock() != batch.base_storage_overlay
            || !same_private_outputs(
                transaction.private_outputs.as_ref(),
                batch.base_private_outputs.as_ref(),
            )
        {
            return Err(CassieError::Execution(
                "session transaction changed while statement was executing".to_string(),
            ));
        }

        // Complete nested fork ownership transfer before publishing any rows
        // or catalog changes into this parent statement.
        let batch_transaction = batch.session.transaction.lock();
        let mut published = batch_transaction.storage_overlay.lock().clone();
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
        let request = controls
            .as_ref()
            .map(crate::runtime::QueryExecutionControls::storage_request);
        {
            let parent = transaction.storage_overlay.lock();
            published.inherit_sequence_fork_lease(&parent, request.as_ref())?;
        }

        // Transferring the existing private write owners is enough when this
        // statement is still based on the current rows. Concurrent unrelated
        // mutations merge into a separately admitted directory before publishing.
        let writes = if Arc::ptr_eq(&transaction.writes, &batch.base_writes) {
            delta.working
        } else {
            merged_write_delta(&transaction.writes, &delta, controls.as_ref())?
        };
        let intents = transaction.conflict_intents.published(
            &batch.base_conflict_intents,
            delta.conflict_intents,
            controls.as_ref(),
        )?;
        transaction.writes = writes;
        transaction.conflict_intents = intents;
        transaction.catalog_overlay = batch_transaction
            .catalog_overlay
            .as_ref()
            .map(Catalog::detached_transaction_snapshot);
        transaction.catalog_base_version = batch_transaction.catalog_base_version;
        transaction.catalog_views = batch_transaction.catalog_views.clone();
        *transaction.storage_overlay.lock() = published;
        transaction
            .private_outputs
            .clone_from(&batch_transaction.private_outputs);
        Ok(())
    }
}

fn same_private_outputs(
    left: Option<&Arc<crate::app::PrivateOutputs>>,
    right: Option<&Arc<crate::app::PrivateOutputs>>,
) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

impl StatementMutationBatch {
    pub(crate) fn session(&self) -> &CassieSession {
        &self.session
    }

    pub(crate) const fn has_enclosing_transaction(&self) -> bool {
        self.base_transaction_active
    }

    pub(crate) const fn unique_owner_id(&self) -> uuid::Uuid {
        self.base_unique_owner_id
    }

    pub(crate) fn changed_row_ids(
        &self,
    ) -> Result<std::collections::BTreeMap<String, std::collections::BTreeSet<String>>, CassieError>
    {
        let mut ids = std::collections::BTreeMap::<_, std::collections::BTreeSet<_>>::new();
        for row in self.delta()?.rows {
            ids.entry(row.collection).or_default().insert(row.id);
        }
        Ok(ids)
    }

    pub(crate) fn matches_current_owner(&self, current: &CassieSession) -> bool {
        self.matches_owner_state(&current.transaction.lock())
    }

    fn matches_owner_state(&self, transaction: &SessionTransactionState) -> bool {
        let expected_status = if self.base_transaction_active {
            SessionTransactionStatus::InTransaction
        } else {
            SessionTransactionStatus::Idle
        };
        transaction.status == expected_status
            && transaction.generation == self.base_generation
            && transaction.rollback_epoch == self.base_rollback_epoch
            && transaction.unique_owner_id == self.base_unique_owner_id
    }

    pub(in crate::app) fn into_session(self) -> CassieSession {
        self.session
    }

    fn delta(&self) -> Result<StatementMutationDelta, CassieError> {
        let transaction = self.session.transaction.lock();
        if transaction.status != SessionTransactionStatus::InTransaction {
            return Err(CassieError::Execution(
                "statement mutation batch is not active".to_string(),
            ));
        }
        if transaction.conflict_intents.len() < self.base_conflict_intents.len() {
            return Err(CassieError::Execution(
                "statement mutation changed prior conflict intents".to_string(),
            ));
        }

        let controls = write_memory::controls();
        let mut row_memory = controls
            .as_ref()
            .map(|controls| controls.reserve_query_memory(0))
            .transpose()?;
        let mut rows = Vec::new();
        for (collection, working_rows) in transaction.writes.iter() {
            let base_rows = self.base_writes.get(collection);
            if base_rows.is_some_and(|base| Arc::ptr_eq(base, working_rows)) {
                continue;
            }
            for (id, change) in working_rows.iter() {
                if base_rows.and_then(|base| base.get(id)) != Some(change) {
                    push_row_mutation(&mut rows, &mut row_memory, collection, id)?;
                }
            }
        }
        for (collection, base_rows) in self.base_writes.iter() {
            let working_rows = transaction.writes.get(collection);
            if working_rows.is_some_and(|working| Arc::ptr_eq(working, base_rows)) {
                continue;
            }
            for id in base_rows.keys() {
                if working_rows.is_none_or(|working| !working.contains_key(id)) {
                    push_row_mutation(&mut rows, &mut row_memory, collection, id)?;
                }
            }
        }

        Ok(StatementMutationDelta {
            rows,
            working: transaction.writes.clone(),
            _row_memory: row_memory,
            conflict_intents: transaction.conflict_intents.clone(),
        })
    }
}

fn push_row_mutation(
    rows: &mut Vec<StatementRowMutation>,
    memory: &mut Option<crate::runtime::QueryMemoryReservation>,
    collection: &str,
    id: &str,
) -> Result<(), CassieError> {
    if let Some(memory) = memory {
        crate::runtime::owned_memory::grow_vec(rows, 1, memory)?;
        memory.try_grow(collection.len().checked_add(id.len()).ok_or_else(|| {
            CassieError::ResourceLimit("statement write delta accounting overflow".to_owned())
        })?)?;
    }
    rows.push(StatementRowMutation {
        collection: collection.to_owned(),
        id: id.to_owned(),
    });
    Ok(())
}

fn merged_write_delta(
    current: &SharedTransactionWrites,
    delta: &StatementMutationDelta,
    controls: Option<&crate::runtime::QueryExecutionControls>,
) -> Result<SharedTransactionWrites, CassieError> {
    let mut merged = current.clone();
    for mutation in &delta.rows {
        let after = delta
            .working
            .get(&mutation.collection)
            .and_then(|rows| rows.get(&mutation.id));
        if let Some(after) = after {
            let root = WriteMap::make_mut(&mut merged, controls, |_| Ok(0))?;
            if let Some(rows) = root.get_mut(&mutation.collection) {
                WriteMap::make_mut(rows, controls, row_bytes)?.insert_clone(
                    &mutation.id,
                    after,
                    controls,
                    row_bytes,
                )?;
            } else {
                let mut rows = WriteMap::default();
                rows.insert_clone(&mutation.id, after, controls, row_bytes)?;
                root.insert(
                    mutation.collection.clone(),
                    Arc::new(rows),
                    controls,
                    |_| Ok(0),
                )?;
            }
        } else {
            write_memory::remove_row(&mut merged, &mutation.collection, &mutation.id, controls)?;
        }
    }
    Ok(merged)
}

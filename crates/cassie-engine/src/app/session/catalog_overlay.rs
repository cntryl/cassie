//! Session-owned catalog changes and admitted immutable read compositions.

use super::{Arc, CassieSession, Catalog, Mutex, StorageOverlay};
use crate::app::PrivateOutputs;
use crate::catalog::{ControlledCatalogSnapshot, DatabaseMeta};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;

#[derive(Debug, Clone, Default)]
pub(super) struct TransactionCatalogViews {
    // Statement reads retain and account for the transaction's Arc allocation.
    // Keep DDL-only payloads outside that allocation.
    base: Option<Arc<TransactionCatalogBase>>,
    sql: Option<(u64, Arc<ControlledCatalogSnapshot>)>,
    descriptors: Option<((u64, u64), Arc<ControlledCatalogSnapshot>)>,
    untracked_ddl_dependencies: bool,
    row_dependent_ddl: bool,
    /// The statement publishes its own rows, so no COMMIT checks their tables.
    autocommit: bool,
    /// The truncations committed before the running statement staged a row.
    statement_truncations: Option<u64>,
}

#[derive(Debug)]
enum TransactionCatalogBase {
    RepeatableRead {
        snapshot: Arc<ControlledCatalogSnapshot>,
        owner: Option<DatabaseMeta>,
    },
    ReadCommitted {
        snapshot: Box<Catalog>,
        owner: DatabaseMeta,
        guarded_table: bool,
    },
}

impl TransactionCatalogViews {
    /// The views of a statement that runs outside any transaction.
    pub(super) fn for_autocommit() -> Self {
        Self {
            autocommit: true,
            ..Self::default()
        }
    }

    /// The views of a statement that starts now in this transaction. A nested
    /// statement keeps the start of the one around it.
    pub(super) fn for_statement(&self, truncations: u64) -> Self {
        Self {
            statement_truncations: self.statement_truncations.or(Some(truncations)),
            ..self.clone()
        }
    }

    /// Takes over the catalog changes of a finished `statement`.
    pub(super) fn adopt(&mut self, statement: &Self) {
        *self = Self {
            statement_truncations: self.statement_truncations,
            ..statement.clone()
        };
    }

    pub(super) const fn is_autocommit(&self) -> bool {
        self.autocommit
    }

    pub(super) const fn statement_truncations(&self) -> Option<u64> {
        self.statement_truncations
    }

    /// The published catalog that a READ COMMITTED transaction has built its
    /// own schema changes on. Its statements no longer see a later one.
    pub(super) fn read_committed_base(&self) -> Option<&Catalog> {
        match self.base.as_deref()? {
            TransactionCatalogBase::ReadCommitted { snapshot, .. } => Some(snapshot),
            TransactionCatalogBase::RepeatableRead { .. } => None,
        }
    }

    fn repeatable_snapshot(&self) -> Option<&ControlledCatalogSnapshot> {
        match self.base.as_deref()? {
            TransactionCatalogBase::RepeatableRead { snapshot, .. } => Some(snapshot),
            TransactionCatalogBase::ReadCommitted { .. } => None,
        }
    }
}

impl CassieSession {
    #[doc(hidden)]
    #[must_use]
    pub fn transaction_catalog_overlay(&self) -> Option<Catalog> {
        let transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction).ok()?;
        transaction.catalog_overlay.clone()
    }

    /// The catalog with the changes of the open transaction, for a NOTICE that
    /// is decided before the statement's operation has joined the transaction.
    pub(crate) fn notice_catalog_overlay(&self) -> Option<Catalog> {
        self.transaction.lock().catalog_overlay.clone()
    }

    #[doc(hidden)]
    pub fn transaction_catalog_version(&self) -> Option<u64> {
        self.transaction
            .lock()
            .catalog_overlay
            .as_ref()
            .map(Catalog::version)
    }

    /// Invalidates the cached descriptor view after a published advance. Without
    /// an admitted base the overlay is the statement's read view, so it mirrors
    /// the advanced cursor in place.
    pub(crate) fn mirror_published_sequence_cursor(&self, metadata: &crate::catalog::SequenceMeta) {
        let mut transaction = self.transaction.lock();
        if self.ensure_operation_current_locked(&transaction).is_err() {
            return;
        }
        transaction.catalog_views.descriptors = None;
        if transaction.repeatable_read.is_none() {
            if let Some(overlay) = transaction.catalog_overlay.as_ref() {
                overlay.update_sequence_cursor(metadata);
            }
        }
    }

    /// The caller holds the current catalog publication guard. Compare owning
    /// database metadata before binding, including no-op DDL dependencies.
    pub(crate) fn check_repeatable_catalog_write(
        &self,
        current: &Catalog,
        database: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let transaction = self.transaction.lock();
        let Some(owner) = transaction.repeatable_read.as_ref() else {
            return Ok(());
        };
        if transaction.modes.read_only == Some(false)
            && !current.matches_database_transaction_metadata(
                owner.catalog(),
                database,
                false,
                controls,
            )?
        {
            return Err(CassieError::Transaction {
                kind: cassie_runtime::error::TransactionErrorKind::SerializationFailure,
                message: "catalog metadata changed during REPEATABLE READ DDL".to_owned(),
            });
        }
        Ok(())
    }

    pub(crate) fn begin_transaction_catalog_overlay(
        &self,
        catalog: &Catalog,
        database: &str,
        guarded_table: bool,
        controls: &QueryExecutionControls,
    ) -> Result<Catalog, CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.catalog_overlay.is_none() {
            let owner = catalog.get_database(database);
            let overlay = if transaction.repeatable_read.is_some() {
                // The repeatable descriptor and SQL views compose a catalog
                // delta, so they need the entire admitted base.
                let snapshot = catalog.snapshot_with_controls(controls)?;
                let overlay = snapshot.catalog().detached_transaction_snapshot();
                transaction.catalog_views.base =
                    Some(Arc::new(TransactionCatalogBase::RepeatableRead {
                        snapshot,
                        owner,
                    }));
                overlay
            } else if let Some(owner) = owner {
                // READ COMMITTED keeps only publication dependencies as its
                // base. It does not need to retain a second full catalog.
                // Both come from one capture: what a concurrent writer changes
                // in between would count as a change of this transaction.
                let (snapshot, overlay) = if guarded_table {
                    let snapshot = catalog.detached_database_transaction_base(&owner);
                    let overlay = snapshot.fork_guarded_table_snapshot();
                    (snapshot, overlay)
                } else {
                    let overlay = catalog.detached_transaction_snapshot();
                    (overlay.detached_database_transaction_base(&owner), overlay)
                };
                transaction.catalog_views.base =
                    Some(Arc::new(TransactionCatalogBase::ReadCommitted {
                        snapshot: Box::new(snapshot),
                        owner,
                        guarded_table,
                    }));
                overlay
            } else {
                catalog.detached_transaction_snapshot()
            };
            transaction.catalog_base_version = Some(overlay.version());
            transaction.catalog_overlay = Some(overlay);
        }
        Ok(transaction
            .catalog_overlay
            .as_ref()
            .expect("initialized above")
            .clone())
    }

    /// SQL metadata uses the initial transaction view plus only own DDL changes.
    pub(crate) fn command_catalog_snapshot(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Arc<ControlledCatalogSnapshot>>, CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        let Some(initial) = transaction
            .repeatable_read
            .as_ref()
            .map(|owner| owner.catalog_owner())
        else {
            return Ok(None);
        };
        let (Some(base), Some(overlay)) = (
            transaction.catalog_views.repeatable_snapshot(),
            &transaction.catalog_overlay,
        ) else {
            return Ok(Some(initial));
        };
        let version = overlay.version();
        let published = self.publication_catalog();
        let staged = transaction
            .storage_overlay
            .lock()
            .staged_sequence_object_ids(&controls.storage_request())?;
        // Published sequence cursors are not transactional: the view always
        // reports the current cursor, apart from sequences this transaction
        // stages itself.
        let refresh = |view: &Arc<ControlledCatalogSnapshot>| {
            if let Some(published) = &published {
                view.catalog()
                    .refresh_published_sequence_cursors(published, &staged);
            }
        };
        if let Some((cached_version, cached)) = &transaction.catalog_views.sql {
            if *cached_version == version {
                refresh(cached);
                return Ok(Some(Arc::clone(cached)));
            }
        }
        let merged = initial
            .catalog()
            .snapshot_with_delta(base.catalog(), overlay, controls)?;
        refresh(&merged);
        transaction.catalog_views.sql = Some((version, Arc::clone(&merged)));
        Ok(Some(merged))
    }

    /// Ordinary descriptor/authorization lookup stays current and includes own
    /// DDL. Keep this owner alive for every Catalog alias used by the command.
    pub(crate) fn command_descriptor_snapshot(
        &self,
        current: &Catalog,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Arc<ControlledCatalogSnapshot>>, CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        Self::command_descriptor_snapshot_locked(&mut transaction, current, controls)
    }

    pub(super) fn command_descriptor_snapshot_locked(
        transaction: &mut super::SessionTransactionState,
        current: &Catalog,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Arc<ControlledCatalogSnapshot>>, CassieError> {
        if transaction.repeatable_read.is_none() {
            return Ok(None);
        }
        let (Some(base), Some(overlay)) = (
            transaction.catalog_views.repeatable_snapshot(),
            &transaction.catalog_overlay,
        ) else {
            return Ok(None);
        };
        let version = (current.version(), overlay.version());
        if let Some((cached_version, cached)) = &transaction.catalog_views.descriptors {
            if *cached_version == version {
                return Ok(Some(Arc::clone(cached)));
            }
        }
        let merged = current.snapshot_with_delta(base.catalog(), overlay, controls)?;
        transaction.catalog_views.descriptors = Some((version, Arc::clone(&merged)));
        Ok(Some(merged))
    }

    pub(crate) fn mark_untracked_ddl_dependencies(&self) {
        self.transaction
            .lock()
            .catalog_views
            .untracked_ddl_dependencies = true;
    }

    /// The pending change also holds data that it computed from rows.
    pub(crate) fn mark_row_dependent_ddl(&self) {
        self.transaction.lock().catalog_views.row_dependent_ddl = true;
    }

    pub(crate) fn catalog_changes_are_row_independent(&self) -> bool {
        !self.transaction.lock().catalog_views.row_dependent_ddl
    }

    pub(crate) fn catalog_supports_table_rebase(&self) -> bool {
        !self
            .transaction
            .lock()
            .catalog_views
            .untracked_ddl_dependencies
    }

    pub(crate) fn transaction_catalog_base_version(&self) -> Option<u64> {
        self.transaction.lock().catalog_base_version
    }

    pub(crate) fn with_catalog_publication_base<T>(
        &self,
        publish: impl FnOnce(Option<&Catalog>, Option<&DatabaseMeta>, bool) -> T,
    ) -> T {
        let transaction = self.transaction.lock();
        match transaction.catalog_views.base.as_deref() {
            Some(TransactionCatalogBase::RepeatableRead { snapshot, owner }) => {
                publish(Some(snapshot.catalog()), owner.as_ref(), false)
            }
            Some(TransactionCatalogBase::ReadCommitted {
                snapshot,
                owner,
                guarded_table,
            }) => publish(Some(snapshot), Some(owner), *guarded_table),
            None => publish(None, None, false),
        }
    }

    pub(crate) fn prune_transaction_sequence_cursors(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let transaction = self.transaction.lock();
        let overlay = transaction.storage_overlay.lock();
        overlay
            .prune_sequence_cursors_with(
                transaction
                    .savepoints
                    .iter()
                    .map(|savepoint| &savepoint.storage_overlay),
                &controls.storage_request(),
            )
            .map_err(CassieError::from)
    }

    pub(crate) fn transaction_storage_overlay(
        &self,
    ) -> Result<Arc<Mutex<StorageOverlay>>, CassieError> {
        let transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        Ok(Arc::clone(&transaction.storage_overlay))
    }

    pub(crate) fn transaction_storage_overlay_snapshot(&self) -> StorageOverlay {
        self.transaction.lock().storage_overlay.lock().clone()
    }

    /// Whether this transaction truncated the table with `storage_id`.
    pub(crate) fn has_truncated(&self, storage_id: u64) -> bool {
        self.transaction
            .lock()
            .storage_overlay
            .lock()
            .truncates_relation(storage_id)
    }

    pub(crate) fn transaction_private_outputs(&self) -> Option<Arc<PrivateOutputs>> {
        self.transaction.lock().private_outputs.clone()
    }

    pub(crate) fn rename_private_materialized_output(&self, previous: &str, next: &str) {
        let mut transaction = self.transaction.lock();
        if let Some(outputs) = transaction
            .private_outputs
            .as_mut()
            .filter(|map| map.contains_key(previous))
        {
            let outputs = Arc::make_mut(outputs);
            if let Some(read) = outputs.remove(previous) {
                outputs.insert(next.to_owned(), read);
            }
        }
    }
}

#[cfg(test)]
mod tests;

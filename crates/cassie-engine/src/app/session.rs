mod bound_read;
#[doc(hidden)]
pub use bound_read::{BoundReadScope, BoundReadView};
mod catalog_overlay;
mod copy_owner;
mod projection_write;
mod publication_fence;
use cassie_core::types::packed_document::PackedDocument;
pub(crate) use copy_owner::CopyBindingContext;
#[doc(hidden)]
pub use copy_owner::CopyCommandOwner;
pub(crate) use projection_write::is_projection_write_mode;
use projection_write::ProjectionWriteMode;
pub(crate) use publication_fence::PublicationFenceScope;
mod command_catalog;
mod conflict_intents;
pub(crate) use command_catalog::CommandCatalogScope;
pub(crate) use conflict_intents::{ConflictIntents, OwnedConflictIntent, SharedConflictSource};
mod failure_authority;
#[cfg(test)]
mod local_search_path_tests;
mod search_path;
mod sequence_effect;
#[cfg(test)]
mod sequence_effect_tests;
#[cfg(test)]
mod set_after_local_tests;
#[cfg(test)]
mod shared_setting_tests;
#[cfg(test)]
mod truncate_owner_tests;
mod wire_failure;
#[cfg(test)]
mod wire_failure_tests;
#[doc(hidden)]
pub use failure_authority::{FailureAuthority, FailureAuthorityIdentity};
mod collection_changes;
pub(super) mod foreign_key_timing;
mod savepoints;
mod shared_list;
mod staged_discard;
mod staged_index;
mod staged_keys;
mod staged_target;
mod transaction_snapshot;
use transaction_snapshot::TransactionReadSnapshot;

mod statement_batch;
mod statement_read;
mod statement_rows;
mod statement_rules;
mod statement_text;
mod write_memory;
pub(crate) use collection_changes::{CollectionChanges, StagedRowCursor};
pub(crate) use staged_index::StagedIndexScan;
pub(crate) use statement_read::{
    PrivateOutputs, SessionReadScope, StatementDataRead, StatementReadControls, StatementReadScope,
};
use write_memory::WriteMap;

mod owned_setting;
#[path = "session/random_state.rs"]
mod random_state;
pub(crate) use random_state::SessionRandom;
mod setting_control;
pub use setting_control::IdleTimeoutKind;
mod setting_writes;
mod sql_objects;
pub(crate) use sql_objects::{
    CursorOptions, SessionCursor, SessionObjects, SessionPrepared, MAX_CURSORS_PER_SESSION,
    MAX_PREPARED_PER_SESSION,
};
mod temporal_context;
pub(crate) use temporal_context::setting_zone;
mod transaction_control;
#[path = "session/transaction_origin.rs"]
mod transaction_origin;

use super::session_settings::SessionSettings;
#[cfg(test)]
use super::BTreeMap;
use super::{normalize_role_name, Arc, Mutex, Serialize, TransactionIsolation};
use crate::catalog::{Catalog, DEFAULT_SCHEMA};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{AddedColumnValues, StorageOverlay};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct CassieSession {
    #[serde(skip)]
    statement_text: Option<Arc<statement_text::StatementText>>,
    /// Execution-local lineage; independent commands install their own owner.
    #[serde(skip)]
    operation_failure_authority: Option<FailureAuthority>,
    pub user: String,
    pub database: Option<String>,
    #[serde(skip)]
    access: SessionAccess,
    #[serde(skip)]
    pub(super) aws_iam_authority: Option<Arc<super::iam_roles::AwsIamAuthority>>,
    #[serde(skip)]
    pub(super) external_role: Option<Arc<super::ExternalRoleAuthority>>,
    #[serde(skip)]
    pub(super) schema_context: Arc<super::session_schema::OwnedSessionSchemaContext>,
    #[serde(skip)]
    pub(super) temporary: Arc<std::sync::OnceLock<super::temporary_tables::TemporaryTables>>,
    #[serde(skip)]
    search_path: Arc<Mutex<Vec<String>>>,
    #[serde(skip)]
    settings: Arc<Mutex<SessionSettings>>,
    #[serde(skip)]
    backend: Arc<super::session_activity::SessionBackend>,
    #[serde(skip)]
    pgwire_runtime: std::sync::Weak<crate::runtime::RuntimeState>,
    #[serde(skip)]
    transaction: Arc<Mutex<SessionTransactionState>>,
    /// Serializes staged-storage-plus-catalog publication against readers.
    #[serde(skip)]
    publication_fence: publication_fence::PublicationFence,
    #[serde(skip)]
    transaction_unique_waits: Arc<Mutex<Option<Arc<super::TransactionUniqueWaits>>>>,
    #[serde(skip)]
    pub(super) advisory_locks: Arc<super::advisory_locks::SessionAdvisoryLocks>,
    #[serde(skip)]
    defer_unique_wait_duplicate: Arc<AtomicBool>,
    /// A statement fork or a modifying WITH body checks its references only
    /// after the complete statement has run.
    #[serde(skip)]
    pub(crate) defer_foreign_keys: bool,
    #[serde(skip)]
    owns_transaction_lifecycle: bool,
    /// Present only in the fork that runs one statement.
    #[serde(skip)]
    statement_rules: Option<Arc<statement_rules::StatementRules>>,
    /// Present while a statement with several data-changing queries runs.
    #[serde(skip)]
    statement_rows: Option<statement_rows::StatementRows>,
    #[serde(skip)]
    procedure_calls: Arc<Mutex<Vec<String>>>,
    #[serde(skip)]
    pub(super) sequence_values: Arc<Mutex<super::session_sequences::SessionSequenceValues>>,
    #[serde(skip)]
    random: Arc<Mutex<SessionRandom>>,
    /// SQL and protocol prepared statements and open cursors.
    #[serde(skip)]
    session_objects: Arc<Mutex<SessionObjects>>,
    /// The transaction generation and its `transaction_timestamp()`.
    #[serde(skip)]
    transaction_clock: Arc<Mutex<Option<(u64, i64)>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionAccess {
    TrustedEmbedded,
    AuthenticatedAdmin,
    AuthenticatedReadOnly,
}

#[derive(Debug, Clone)]
struct SessionTransactionState {
    status: SessionTransactionStatus,
    implicit: bool,
    implicit_scope: transaction_origin::ImplicitScope,
    isolation: Option<TransactionIsolation>,
    modes: crate::sql::ast::TransactionModes,
    has_query: bool,
    generation: u64,
    rollback_epoch: u64,
    repeatable_read: Option<Arc<TransactionReadSnapshot>>,
    unique_owner_id: Uuid,
    writes: SharedTransactionWrites,
    conflict_intents: ConflictIntents,
    savepoints: Vec<SessionSavepoint>,
    catalog_overlay: Option<Catalog>,
    catalog_base_version: Option<u64>,
    catalog_views: catalog_overlay::TransactionCatalogViews,
    storage_overlay: Arc<Mutex<StorageOverlay>>,
    private_outputs: Option<Arc<PrivateOutputs>>,
    session_state: Option<SessionStateSnapshot>,
    /// Settings changed by `SET LOCAL`, restored when the transaction ends.
    local_settings: Vec<String>,
    /// The last session-level `SET`/`RESET` result per setting in this
    /// transaction, which `SET LOCAL` restoration must not undo.
    session_writes: setting_writes::SessionWrites,
    /// Declared projection write mode and sticky effect history, shared with
    /// every statement fork of this transaction.
    projection_write: Arc<projection_write::ProjectionWriteAuthority>,
    /// Set while COMMIT owns the transaction: its writes and declared mode are
    /// frozen, and a statement fork can no longer publish into it (#1279).
    sealed_for_commit: bool,
    /// The thread running that COMMIT. Only it may fail the sealed transaction.
    commit_thread: Option<std::thread::ThreadId>,
    /// A failure another thread reported while COMMIT owned the transaction.
    /// It applies only if COMMIT leaves the transaction open (#1290).
    deferred_failure: DeferredFailure,
    constraint_timing: foreign_key_timing::ConstraintTiming,
}

/// A failure another thread reported while COMMIT owned the transaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DeferredFailure {
    #[default]
    None,
    Pending,
}

impl SessionTransactionState {
    /// Whether this thread may mark the transaction failed. While a COMMIT owns
    /// the transaction, an error from another thread's statement (for example a
    /// refused `ROLLBACK`) must not change the outcome the COMMIT will report.
    fn may_be_failed_by_current_thread(&self) -> bool {
        !self.sealed_for_commit || self.commit_thread == Some(std::thread::current().id())
    }

    /// Fails an open transaction, or remembers the failure for the end of the
    /// COMMIT when another thread owns the transaction.
    fn fail_or_defer(&mut self) {
        if self.status != SessionTransactionStatus::InTransaction {
            return;
        }
        if self.may_be_failed_by_current_thread() {
            self.status = SessionTransactionStatus::Failed;
        } else {
            self.deferred_failure = DeferredFailure::Pending;
        }
    }
}

#[derive(Debug, Clone)]
struct SessionStateSnapshot {
    search_path: Vec<String>,
    settings: SessionSettings,
}

#[derive(Debug, Clone)]
struct SessionSavepoint {
    name: String,
    /// Cursors declared after this mark close on rollback to the savepoint.
    object_mark: u64,
    modes: crate::sql::ast::TransactionModes,
    constraint_timing: foreign_key_timing::ConstraintTiming,
    projection_write_mode: ProjectionWriteMode,
    writes: SharedTransactionWrites,
    conflict_intents: ConflictIntents,
    catalog_overlay: Option<Catalog>,
    catalog_base_version: Option<u64>,
    catalog_views: catalog_overlay::TransactionCatalogViews,
    storage_overlay: StorageOverlay,
    private_outputs: Option<Arc<PrivateOutputs>>,
    session_state: SessionStateSnapshot,
    claims: super::transaction_unique_waits::ClaimMark,
    _memory: Option<Arc<cassie_runtime::controls::QueryMemoryReservation>>,
    /// How many advisory locks the transaction had taken.
    advisory_locks: usize,
    session_writes: setting_writes::SessionWrites,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum SessionTransactionStatus {
    Idle,
    InTransaction,
    Failed,
}

const MAX_SAVEPOINTS_PER_TRANSACTION: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TransactionRowChange {
    Upsert(PackedDocument),
    Delete,
}

impl TransactionRowChange {
    fn upsert(payload: &serde_json::Value) -> Result<Self, CassieError> {
        Ok(Self::Upsert(PackedDocument::pack(payload)?))
    }
}

type SharedCollectionChanges = Arc<CollectionChanges>;
type TransactionWrites = WriteMap<SharedCollectionChanges>;
type SharedTransactionWrites = Arc<TransactionWrites>;

#[derive(Debug, Clone, Default)]
pub(crate) struct StagedWriteSnapshot {
    changes: SharedCollectionChanges,
}

#[derive(Debug)]
pub(crate) struct StatementMutationBatch {
    session: CassieSession,
    base_transaction_active: bool,
    base_generation: u64,
    base_rollback_epoch: u64,
    base_unique_owner_id: uuid::Uuid,
    base_writes: SharedTransactionWrites,
    base_conflict_intents: ConflictIntents,
    base_catalog_overlay: Option<Catalog>,
    base_catalog_base_version: Option<u64>,
    base_storage_overlay: StorageOverlay,
    base_private_outputs: Option<Arc<PrivateOutputs>>,
}

#[derive(Debug)]
struct StatementRowMutation {
    collection: String,
    id: String,
}

#[derive(Debug)]
struct StatementMutationDelta {
    rows: Vec<StatementRowMutation>,
    working: SharedTransactionWrites,
    _row_memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
    conflict_intents: ConflictIntents,
}

impl StagedWriteSnapshot {
    #[must_use]
    fn matching(writes: &TransactionWrites, collection: &str) -> Self {
        writes
            .iter()
            .find(|(name, _)| crate::catalog::name_matches(name, collection))
            .map_or_else(Self::default, |(_, changes)| Self {
                changes: Arc::clone(changes),
            })
    }

    #[must_use]
    pub(crate) fn ordered_changes(&self) -> &CollectionChanges {
        &self.changes
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    #[must_use]
    fn shared_changes(&self) -> SharedCollectionChanges {
        Arc::clone(&self.changes)
    }

    fn retained_bytes(&self) -> Result<usize, CassieError> {
        self.changes.retained_bytes()
    }
}

fn staged_snapshot_accounting_overflow() -> CassieError {
    CassieError::ResourceLimit("staged snapshot retained memory accounting overflow".to_owned())
}

impl CassieSession {
    #[must_use]
    pub fn new(user: String, database: Option<String>) -> Self {
        Self::with_access(user, database, SessionAccess::TrustedEmbedded)
    }

    pub(crate) fn authenticated(user: String, database: Option<String>, is_admin: bool) -> Self {
        let access = if is_admin {
            SessionAccess::AuthenticatedAdmin
        } else {
            SessionAccess::AuthenticatedReadOnly
        };
        Self::with_access(user, database, access)
    }

    /// Creates an authenticated session for cross-crate transport fixtures.
    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    #[must_use]
    pub fn authenticated_for_test(user: String, database: Option<String>, is_admin: bool) -> Self {
        Self::authenticated(user, database, is_admin)
    }

    /// Bind rollback observation to the authenticated connection's runtime.
    #[doc(hidden)]
    pub fn observe_pgwire_rollbacks(&mut self, runtime: &Arc<crate::runtime::RuntimeState>) {
        self.pgwire_runtime = Arc::downgrade(runtime);
    }

    fn with_access(user: String, database: Option<String>, access: SessionAccess) -> Self {
        Self {
            statement_text: None,
            operation_failure_authority: None,
            user: normalize_role_name(user),
            database,
            access,
            aws_iam_authority: None,
            external_role: None,
            schema_context: Arc::new(super::session_schema::OwnedSessionSchemaContext::empty()),
            temporary: Arc::default(),
            search_path: Arc::new(Mutex::new(vec![DEFAULT_SCHEMA.to_string()])),
            settings: Arc::new(Mutex::new(SessionSettings::default())),
            backend: Arc::default(),
            pgwire_runtime: std::sync::Weak::new(),
            sequence_values: Arc::default(),
            publication_fence: Arc::default(),
            transaction: Arc::new(Mutex::new(SessionTransactionState {
                status: SessionTransactionStatus::Idle,
                implicit: false,
                implicit_scope: transaction_origin::ImplicitScope::default(),
                isolation: None,
                modes: crate::sql::ast::TransactionModes::default(),
                has_query: false,
                generation: 0,
                rollback_epoch: 0,
                repeatable_read: None,
                unique_owner_id: Uuid::new_v4(),
                writes: SharedTransactionWrites::default(),
                conflict_intents: ConflictIntents::default(),
                savepoints: Vec::new(),
                catalog_overlay: None,
                catalog_base_version: None,
                catalog_views: catalog_overlay::TransactionCatalogViews::default(),
                storage_overlay: Arc::new(Mutex::new(StorageOverlay::default())),
                private_outputs: None,
                session_state: None,
                local_settings: Vec::new(),
                session_writes: setting_writes::SessionWrites::default(),
                projection_write: Arc::default(),
                sealed_for_commit: false,
                commit_thread: None,
                deferred_failure: DeferredFailure::None,
                constraint_timing: foreign_key_timing::ConstraintTiming::default(),
            })),
            transaction_unique_waits: Arc::default(),
            advisory_locks: Arc::default(),
            defer_unique_wait_duplicate: Arc::new(AtomicBool::new(false)),
            defer_foreign_keys: false,
            owns_transaction_lifecycle: true,
            statement_rules: None,
            statement_rows: None,
            procedure_calls: Arc::new(Mutex::new(Vec::new())),
            random: Arc::new(Mutex::new(SessionRandom::default())),
            session_objects: Arc::default(),
            transaction_clock: Arc::default(),
        }
    }

    pub(crate) fn attach_transaction_unique_waits(
        &self,
        waits: Arc<super::TransactionUniqueWaits>,
    ) {
        *self.transaction_unique_waits.lock() = Some(waits);
    }

    pub(crate) fn transaction_unique_waits(&self) -> Option<Arc<super::TransactionUniqueWaits>> {
        self.transaction_unique_waits.lock().clone()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn transaction_unique_owner_id(&self) -> Uuid {
        self.transaction.lock().unique_owner_id
    }

    pub(crate) fn set_defer_unique_wait_duplicate(&self, defer: bool) {
        self.defer_unique_wait_duplicate
            .store(defer, Ordering::Relaxed);
    }

    pub(crate) fn defers_unique_wait_duplicate(&self) -> bool {
        self.defer_unique_wait_duplicate.load(Ordering::Relaxed)
    }

    /// Runs `operation` against this session's `random()` sequence.
    pub(crate) fn with_random<T>(&self, operation: impl FnOnce(&mut SessionRandom) -> T) -> T {
        operation(&mut self.random.lock())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_authenticated_read_only(&self) -> bool {
        self.access == SessionAccess::AuthenticatedReadOnly
    }

    pub(crate) fn is_network_authenticated(&self) -> bool {
        self.access != SessionAccess::TrustedEmbedded
    }

    #[doc(hidden)]
    #[must_use]
    pub fn transaction_status_snapshot(&self) -> SessionTransactionStatus {
        self.transaction.lock().status
    }

    #[must_use]
    pub fn transaction_status(&self) -> &'static str {
        match self.transaction_status_snapshot() {
            SessionTransactionStatus::Idle => "idle",
            SessionTransactionStatus::InTransaction => "in_transaction",
            SessionTransactionStatus::Failed => "failed",
        }
    }

    #[must_use]
    pub fn current_database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    #[must_use]
    pub fn current_schema(&self) -> String {
        self.current_existing_schema()
            .unwrap_or_else(|| DEFAULT_SCHEMA.to_string())
    }

    fn session_state_snapshot(&self) -> SessionStateSnapshot {
        SessionStateSnapshot {
            search_path: self.search_path(),
            settings: self.settings.lock().clone(),
        }
    }

    fn restore_session_state(&self, state: SessionStateSnapshot) {
        *self.search_path.lock() = state.search_path;
        *self.settings.lock() = state.settings;
    }

    /// Returns the normalized value of a supported session setting.
    ///
    /// # Errors
    ///
    /// Returns an invalid-parameter error when `name` is not in Cassie's
    /// `PostgreSQL` compatibility registry.
    pub fn setting(&self, name: &str) -> Result<String, CassieError> {
        if name.trim().eq_ignore_ascii_case("search_path") {
            let path = self.search_path.lock();
            let entries = path.iter().map(|entry| search_path::shown_entry(entry));
            return Ok(entries.collect::<Vec<_>>().join(", "));
        }
        if let Some(value) = self.transaction_setting(name) {
            return Ok(value.to_string());
        }
        self.settings.lock().get(name)
    }

    /// How many candidates the session wants an HNSW search to keep.
    pub(crate) fn chosen_ef_search(&self) -> Option<usize> {
        self.settings.lock().chosen_number("hnsw.ef_search")
    }

    /// How many lists the session wants an `IVFFlat` search to read.
    pub(crate) fn chosen_probes(&self) -> Option<usize> {
        self.settings.lock().chosen_number("ivfflat.probes")
    }

    pub(crate) fn settings_fingerprint(&self) -> u64 {
        crate::runtime::stable_fingerprint(&*self.settings.lock())
    }

    /// Validates and applies a supported session setting.
    ///
    /// # Errors
    ///
    /// Returns an invalid-parameter error for unknown settings or values that
    /// are incompatible with Cassie's fixed `PostgreSQL` compatibility values.
    pub fn set_setting(&self, name: &str, value: &str) -> Result<String, CassieError> {
        if name.trim().eq_ignore_ascii_case("transaction_read_only") {
            return self.set_transaction_read_only(value);
        }
        Self::reject_projection_write_mode_change(name)?;
        if name.trim().eq_ignore_ascii_case(search_path::SEARCH_PATH) {
            self.set_search_path_for_operation(search_path::parse_search_path(value))?;
            return self.setting(name);
        }
        self.apply_session_write(&[name], || self.settings.lock().set(name, value))
    }

    pub(crate) fn backend(&self) -> &Arc<super::session_activity::SessionBackend> {
        &self.backend
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_transaction_active(&self) -> bool {
        self.transaction.lock().status == SessionTransactionStatus::InTransaction
    }

    pub(crate) fn rename_transaction_collections(
        &self,
        renames: &[(String, String)],
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.status != SessionTransactionStatus::InTransaction {
            return Ok(());
        }

        let controls = write_memory::controls();
        let mut writes = transaction.writes.clone();
        let mut intents = transaction.conflict_intents.clone();
        for (current, next) in renames {
            write_memory::rename_collection(&mut writes, current, next, controls.as_ref())?;
            intents.rename_collection(current, next, controls.as_ref())?;
        }
        transaction.writes = writes;
        transaction.conflict_intents = intents;
        Ok(())
    }

    pub(crate) fn rename_transaction_column(
        &self,
        collection: &str,
        current: &str,
        next: &str,
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.status != SessionTransactionStatus::InTransaction {
            return Ok(());
        }

        let current_key = crate::sql::ColumnIdentifierPath::stored_field_key(current);
        let controls = write_memory::controls();
        let mut writes = transaction.writes.clone();
        let mut intents = transaction.conflict_intents.clone();
        write_memory::rename_column(
            &mut writes,
            collection,
            &current_key,
            next,
            controls.as_ref(),
        )?;
        intents.rename_column(collection, &current_key, next, controls.as_ref())?;
        transaction.writes = writes;
        transaction.conflict_intents = intents;
        Ok(())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_transaction_failed(&self) -> bool {
        self.transaction.lock().status == SessionTransactionStatus::Failed
    }

    #[doc(hidden)]
    pub fn mark_transaction_failed(&self) {
        if let Some(authority) = self.operation_failure_authority.as_ref() {
            authority.mark_failed_if_current(self);
            return;
        }
        let mut transaction = self.transaction.lock();
        transaction.fail_or_defer();
    }

    pub(crate) fn preflight_transaction_collections(
        &self,
        collections: &[String],
    ) -> Result<(), CassieError> {
        if collections
            .iter()
            .any(|collection| self.collection_is_cross_database(collection))
        {
            self.mark_transaction_failed();
            return Err(CassieError::Unsupported(
                "cross-database transactions are not supported".to_string(),
            ));
        }
        Ok(())
    }

    pub(crate) fn enter_procedure_call(&self, name: &str) -> Result<(), CassieError> {
        let mut procedure_calls = self.procedure_calls.lock();
        let normalized = name.to_ascii_lowercase();
        if procedure_calls.iter().any(|entry| entry == &normalized) {
            return Err(CassieError::Execution(format!(
                "procedure '{name}' is recursively invoked"
            )));
        }

        procedure_calls.push(normalized);
        Ok(())
    }

    pub(crate) fn leave_procedure_call(&self) {
        let mut procedure_calls = self.procedure_calls.lock();
        procedure_calls.pop();
    }

    pub(crate) fn inside_procedure_call(&self) -> bool {
        !self.procedure_calls.lock().is_empty()
    }

    pub(crate) fn stage_document_write(
        &self,
        collection: &str,
        id: String,
        payload: serde_json::Value,
    ) -> Result<(), CassieError> {
        self.stage_row_change(collection, id, TransactionRowChange::upsert(&payload)?)
    }

    pub(crate) fn stage_document_delete(
        &self,
        collection: &str,
        id: String,
    ) -> Result<(), CassieError> {
        self.stage_row_change(collection, id, TransactionRowChange::Delete)
    }

    pub(crate) fn document_change(
        &self,
        collection: &str,
        id: &str,
    ) -> Option<TransactionRowChange> {
        self.transaction
            .lock()
            .writes
            .get(collection)
            .and_then(|collection_writes| collection_writes.get(id).cloned())
    }

    #[must_use]
    pub(crate) fn staged_write_snapshot(&self, collection: &str) -> StagedWriteSnapshot {
        if let Some(snapshot) = statement_read::captured_snapshot(self, collection) {
            return snapshot;
        }
        StagedWriteSnapshot::matching(&self.transaction.lock().writes, collection)
    }

    pub(super) fn exact_current_write_snapshot(&self, collection: &str) -> StagedWriteSnapshot {
        self.transaction.lock().writes.get(collection).map_or_else(
            StagedWriteSnapshot::default,
            |changes| StagedWriteSnapshot {
                changes: changes.clone(),
            },
        )
    }

    #[must_use]
    pub(crate) fn has_collection_changes(&self, collection: &str) -> bool {
        if let Some(changed) = self.captured_has_collection_changes(collection) {
            return changed;
        }
        self.transaction
            .lock()
            .writes
            .iter()
            .any(|(name, changes)| {
                !changes.is_empty() && crate::catalog::name_matches(name, collection)
            })
    }

    pub(crate) fn transaction_write_collections(&self) -> Vec<String> {
        self.transaction.lock().writes.keys().cloned().collect()
    }

    pub(super) fn transaction_write_snapshot(&self) -> SharedTransactionWrites {
        self.transaction.lock().writes.clone()
    }

    #[cfg(test)]
    pub(crate) fn transaction_writes(
        &self,
    ) -> BTreeMap<String, BTreeMap<String, TransactionRowChange>> {
        self.transaction
            .lock()
            .writes
            .iter()
            .map(|(collection, changes)| {
                let changes = changes
                    .iter()
                    .map(|(id, change)| (id.clone(), change.clone()));
                (collection.clone(), changes.collect())
            })
            .collect()
    }

    /// Gives the staged rows of `collection` their `values` of the column
    /// `field` that `ADD COLUMN` has added.
    pub(crate) fn fill_added_column_in_staged_rows(
        &self,
        collection: &str,
        field: &str,
        values: &AddedColumnValues,
    ) -> Result<(), CassieError> {
        if !self.is_transaction_active() || values.are_null() {
            return Ok(());
        }

        let snapshot = self.transaction_write_snapshot();
        let controls = write_memory::controls();
        for (staged_collection, changes) in snapshot.iter() {
            if !crate::catalog::name_matches(staged_collection, collection) {
                continue;
            }
            for (id, change) in changes.iter() {
                let TransactionRowChange::Upsert(payload) = change else {
                    continue;
                };
                let Some(value) = values.of_row(id) else {
                    continue;
                };
                let payload = payload.unpack();
                let Some(object) = payload.as_object() else {
                    return Err(CassieError::Execution(format!(
                        "staged row '{id}' in '{staged_collection}' is not a JSON object"
                    )));
                };
                if object.contains_key(field) {
                    continue;
                }
                let _scratch = controls
                    .as_ref()
                    .map(|controls| {
                        write_memory::reserve_default_clone(controls, &payload, field, value)
                    })
                    .transpose()?;
                let mut object = object.clone();
                object.insert(field.to_owned(), value.clone());
                self.stage_document_write(
                    staged_collection,
                    id.clone(),
                    serde_json::Value::Object(object),
                )?;
            }
        }
        Ok(())
    }

    /// `DROP COLUMN` discards the column's value from the staged rows, so that
    /// a column added later under the same name starts without it. The rows are
    /// staged again, which counts as a change of each of them.
    pub(crate) fn drop_staged_column(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<(), CassieError> {
        use crate::sql::ColumnIdentifierPath;
        if !self.is_transaction_active() {
            return Ok(());
        }

        let key = ColumnIdentifierPath::stored_field_key(field);
        let snapshot = self.transaction_write_snapshot();
        let controls = write_memory::controls();
        for (staged_collection, changes) in snapshot.iter() {
            if !crate::catalog::name_matches(staged_collection, collection) {
                continue;
            }
            for (id, change) in changes.iter() {
                let TransactionRowChange::Upsert(payload) = change else {
                    continue;
                };
                let payload = payload.unpack();
                let Some(object) = payload.as_object() else {
                    continue;
                };
                let Some(name) = object
                    .keys()
                    .find(|name| ColumnIdentifierPath::stored_field_key(name) == key)
                else {
                    continue;
                };
                let _scratch = controls
                    .as_ref()
                    .map(|controls| {
                        let null = serde_json::Value::Null;
                        write_memory::reserve_default_clone(controls, &payload, name, &null)
                    })
                    .transpose()?;
                let mut object = object.clone();
                object.remove(name);
                self.stage_document_write(
                    staged_collection,
                    id.clone(),
                    serde_json::Value::Object(object),
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn stage_conflict_intent(
        &self,
        source: &Arc<SharedConflictSource>,
        provisional_id: &str,
        payload: &serde_json::Value,
        versions: std::ops::Range<u64>,
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        let catalog_version = transaction.catalog_overlay.as_ref().map(Catalog::version);
        transaction.conflict_intents.stage(
            source,
            provisional_id,
            payload,
            versions,
            catalog_version,
            controls,
        )
    }

    /// How often row `id` has been staged since this transaction proposed it,
    /// or 0 if it did not. `None` when COMMIT has no proposal to resolve.
    pub(crate) fn proposal_version(&self, collection: &str, id: &str) -> Option<u64> {
        let transaction = self.transaction.lock();
        if transaction.conflict_intents.is_empty()
            || transaction.isolation == Some(TransactionIsolation::RepeatableRead)
        {
            return None;
        }
        let staged = StagedWriteSnapshot::matching(&transaction.writes, collection);
        Some(staged.ordered_changes().proposal_version(id))
    }

    pub(crate) fn transaction_conflict_intents(&self) -> ConflictIntents {
        self.transaction.lock().conflict_intents.clone()
    }

    pub(crate) fn clear_conflict_intents(&self) {
        let mut transaction = self.transaction.lock();
        if self.ensure_operation_current_locked(&transaction).is_ok() {
            transaction.conflict_intents.clear();
        }
    }

    fn collection_is_cross_database(&self, collection: &str) -> bool {
        let Some(current_database) = self.current_database() else {
            return false;
        };
        crate::catalog::relation_database_name(collection)
            .is_some_and(|database| !database.eq_ignore_ascii_case(current_database))
    }
}

impl Drop for CassieSession {
    fn drop(&mut self) {
        if !self.owns_transaction_lifecycle || Arc::strong_count(&self.transaction) != 1 {
            return;
        }
        let owner = self.transaction.lock().unique_owner_id;
        if let Some(waits) = self.transaction_unique_waits() {
            waits.release_owner(owner);
        }
    }
}

fn rename_payload_field(payload: &mut serde_json::Value, current_key: &str, next: &str) {
    let Some(fields) = payload.as_object_mut() else {
        return;
    };
    let Some(current) = fields
        .keys()
        .find(|field| crate::sql::ColumnIdentifierPath::stored_field_key(field) == current_key)
        .cloned()
    else {
        return;
    };
    if let Some(value) = fields.remove(&current) {
        fields.insert(next.to_owned(), value);
    }
}

fn replace_owned_name(name: &mut String, next: &str) {
    // Rename admission covers an exact-length copy overlapping the old name.
    drop(std::mem::replace(name, next.to_owned()));
}

/// Renames a stored column name, which `current_key` identifies exactly.
fn rename_stored_column(column: &mut String, current_key: &str, next: &str) {
    if crate::sql::ColumnIdentifierPath::stored_field_key(column) == current_key {
        replace_owned_name(column, next);
    }
}

/// Renames an SQL column reference, folding it as SQL does. Its qualifier stays,
/// and the new name takes the spelling a reference needs, quoted if necessary.
fn rename_column_reference(column: &mut String, current_key: &str, next: &str) {
    use crate::sql::ColumnIdentifierPath;
    let key = ColumnIdentifierPath::reference_field_key(column);
    if key != current_key {
        return;
    }
    // A reference ends with the key of its column, after any qualifier.
    let qualifier = column.strip_suffix(key.as_str()).unwrap_or_default();
    let renamed = format!(
        "{qualifier}{}",
        ColumnIdentifierPath::stored_field_key(next)
    );
    *column = renamed;
}

fn rename_expression_column(expression: &mut crate::sql::ast::Expr, current_key: &str, next: &str) {
    if let crate::sql::ast::Expr::Column(column) = expression {
        rename_column_reference(column, current_key, next);
        return;
    }
    let _ = expression.try_visit_children_mut(|child| {
        rename_expression_column(child, current_key, next);
        Ok::<(), std::convert::Infallible>(())
    });
}

#[cfg(test)]
#[path = "session/savepoint_fork_epoch_tests.rs"]
mod savepoint_fork_epoch_tests;

#[cfg(test)]
#[path = "session/rename_reference_tests.rs"]
mod rename_reference_tests;

#[cfg(test)]
#[path = "session/tests.rs"]
mod tests;

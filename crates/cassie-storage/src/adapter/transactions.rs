use super::publication::{AdapterCommitError, DatabasePublication};
use super::{
    collect_scan, CassieError, ColumnFamilyHandle, FamilyScope, Midge, Query, RawStorageEntry,
    StorageFamily, TransactionMode, WriteOptions, DEFAULT_FAMILY_NAME,
};
use crate::catalog::{
    canonical_relation_name, is_system_schema, parse_name, relation_database_name,
    schema_database_name, ParsedName,
};
use cntryl_midge::ConflictPolicy;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(any(test, feature = "storage-test-hooks"))]
thread_local! {
    static COLLECTION_FLUSH_FAMILY: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "storage-test-hooks"))]
thread_local! {
    static INJECT_NATIVE_COMMIT_UNKNOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static INJECT_NATIVE_ABORT_UNKNOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "storage-test-hooks"))]
pub fn inject_native_commit_unknown_after_success() {
    INJECT_NATIVE_COMMIT_UNKNOWN.with(|flag| flag.set(true));
}

#[cfg(any(test, feature = "storage-test-hooks"))]
pub fn inject_native_commit_unknown_before_commit() {
    INJECT_NATIVE_ABORT_UNKNOWN.with(|flag| flag.set(true));
}

#[cfg(all(
    feature = "replay-benchmark-observation",
    any(test, feature = "storage-test-hooks")
))]
#[path = "transactions/data_policy_test_observer.rs"]
pub mod data_policy_test_observer;

#[path = "transactions/native_commit.rs"]
mod native_commit;
use native_commit::commit_native_transaction;
#[path = "transactions/hash_stage.rs"]
mod hash_stage;
pub(super) use hash_stage::{HashStageTransaction, ProjectionPut};

#[path = "transactions/copy_snapshot.rs"]
mod copy_snapshot;
#[path = "transactions/ddl_directories.rs"]
mod ddl_directories;
pub use copy_snapshot::{CheckpointStorageSnapshot, CopyStorageSnapshot, StagedCheckpointChange};

#[path = "transactions/index_cleanup_guard.rs"]
mod index_cleanup_guard;
pub use index_cleanup_guard::{IndexCleanupCommitGuard, IndexCleanupGateNames};

#[path = "transactions/mutation_error.rs"]
mod mutation_error;
#[path = "transactions/publication.rs"]
mod publication;
#[path = "transactions/sequence_owner.rs"]
pub(super) mod sequence_owner;
pub use mutation_error::AdapterMutationError;
pub use sequence_owner::PreparedSequenceCursorMetadata;

#[path = "transactions/row_fence/mod.rs"]
mod row_fence;
pub(super) use row_fence::admitted_row_keys;
pub use row_fence::RetainedRowFence;

#[derive(Debug, Clone, Default)]
pub struct StorageOverlay {
    pub(crate) changes: BTreeMap<Vec<u8>, StorageMutation>,
    pub(crate) ranges: BTreeSet<(Vec<u8>, Vec<u8>)>,
    sequence_cursors: Arc<sequence_owner::SequenceOwner>,
    sequence_epochs: Option<Arc<sequence_owner::EpochSelections>>,
    sequence_fork: Option<Arc<sequence_owner::SequenceForkLease>>,
    /// Published sequences whose cursor this transaction restarted. They are
    /// allocated from the staged cursor until COMMIT publishes it (#1302).
    restarted_sequences: std::collections::BTreeSet<u64>,
}

impl PartialEq for StorageOverlay {
    fn eq(&self, other: &Self) -> bool {
        self.changes == other.changes
            && self.ranges == other.ranges
            && self.restarted_sequences == other.restarted_sequences
            && self.sequence_epochs.as_deref().map(|owner| &owner.epochs)
                == other.sequence_epochs.as_deref().map(|owner| &owner.epochs)
    }
}
impl Eq for StorageOverlay {}

impl StorageOverlay {
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty() || !self.ranges.is_empty()
    }

    pub fn stage_ranges(&mut self, ranges: impl IntoIterator<Item = (Vec<u8>, Vec<u8>)>) {
        for (start, end) in ranges {
            self.changes.retain(|key, _| {
                key.as_slice() < start.as_slice() || key.as_slice() >= end.as_slice()
            });
            self.ranges.insert((start, end));
        }
    }

    /// Routes later allocations of a restarted published sequence through the
    /// transaction's staged cursor instead of the native, non-transactional one.
    pub fn mark_sequence_restarted(&mut self, object_id: u64) {
        self.restarted_sequences.insert(object_id);
    }

    #[must_use]
    pub fn schema_write_collections(&self) -> Vec<String> {
        let prefix = Midge::schema_collection_prefix();
        self.changes
            .keys()
            .filter_map(|key| super::key_encoding::utf8_suffix_after_prefix(key, &prefix))
            .collect()
    }

    #[must_use]
    pub fn drops_collection(&self, collection: &str, default_database: &str) -> bool {
        let canonical = match parse_name(collection) {
            Ok(ParsedName::Unqualified(name)) => {
                canonical_relation_name(default_database, crate::catalog::DEFAULT_SCHEMA, &name)
            }
            Ok(ParsedName::SchemaQualified { schema, name }) => {
                if is_system_schema(&schema) {
                    format!("{schema}.{name}")
                } else {
                    canonical_relation_name(default_database, &schema, &name)
                }
            }
            Ok(ParsedName::DatabaseQualified {
                database,
                schema,
                name,
            }) => canonical_relation_name(&database, &schema, &name),
            Err(_) => collection.to_string(),
        };
        [
            Midge::collection_schema_key(&canonical),
            Midge::row_schema_key(&canonical),
        ]
        .iter()
        .any(|key| {
            self.changes
                .get(key)
                .is_some_and(|change| change.value.is_none())
        })
    }

    ///
    /// # Errors
    /// Returns an error if cursor metadata cannot be decoded, admitted, or prepared.
    pub fn with_sequence_cursors(
        mut self,
        controls: &crate::adapter::StorageRequestContext<'_>,
    ) -> Result<
        (
            Self,
            Vec<crate::adapter::QueryMemoryReservation>,
            crate::adapter::QueryMemoryReservation,
        ),
        CassieError,
    > {
        let (leases, directory) = self.merge_sequence_cursors(controls)?;
        Ok((self, leases, directory))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExpectedStorageValue {
    Untracked,
    Missing,
    Present(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StorageMutation {
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) ttl_seconds: Option<u64>,
    /// The value observed before this transaction first changed the key.
    pub(crate) expected: ExpectedStorageValue,
}

#[derive(Clone)]
struct ActiveStorageScope {
    midge_identity: usize,
    family_id: cntryl_midge::ColumnFamilyId,
    overlay: Arc<Mutex<StorageOverlay>>,
    stage_writes: bool,
}

thread_local! {
    static ACTIVE_STORAGE_SCOPE: RefCell<Option<ActiveStorageScope>> = const { RefCell::new(None) };
}

pub struct StorageScopeGuard {
    previous: Option<ActiveStorageScope>,
    _thread: PhantomData<Rc<()>>,
}

impl StorageScopeGuard {
    fn enter(scope: ActiveStorageScope) -> Self {
        let previous = ACTIVE_STORAGE_SCOPE.with(|current| current.replace(Some(scope)));
        Self {
            previous,
            _thread: PhantomData,
        }
    }
}

impl Drop for StorageScopeGuard {
    fn drop(&mut self) {
        ACTIVE_STORAGE_SCOPE.with(|current| current.replace(self.previous.take()));
    }
}

pub struct AdapterTransaction {
    inner: Option<cntryl_midge::Transaction>,
    overlay: Option<Arc<Mutex<StorageOverlay>>>,
    stage_writes: bool,
    suppress_commit: bool,
    local_changes: BTreeMap<Vec<u8>, StorageMutation>,
    publication: Option<Arc<DatabasePublication>>,
    row_keys: Option<super::publication::MutationKeys>,
    /// A range delete here may have removed heap rows of any relation.
    heap_ranges: bool,
    /// The publication epoch whose committed heap this read-only snapshot
    /// holds exactly, when known.
    heap_epoch: Option<u64>,
    value_hooks: super::StorageValueHooks,
}

impl AdapterTransaction {
    /// The change tracker of this read-only snapshot's family and the
    /// publication epoch whose committed heap the snapshot holds exactly.
    pub(super) fn heap_snapshot(&self) -> Option<(&Arc<super::publication::ChangeEpochs>, u64)> {
        Some((&self.publication.as_ref()?.epochs, self.heap_epoch?))
    }

    pub(super) fn raw(
        inner: cntryl_midge::Transaction,
        value_hooks: super::StorageValueHooks,
    ) -> Self {
        Self {
            inner: Some(inner),
            overlay: None,
            stage_writes: false,
            suppress_commit: false,
            local_changes: BTreeMap::new(),
            publication: None,
            row_keys: None,
            heap_ranges: false,
            heap_epoch: None,
            value_hooks,
        }
    }

    fn staged(
        inner: cntryl_midge::Transaction,
        overlay: Arc<Mutex<StorageOverlay>>,
        stage_writes: bool,
        suppress_commit: bool,
        value_hooks: super::StorageValueHooks,
    ) -> Self {
        Self {
            inner: Some(inner),
            overlay: Some(overlay),
            stage_writes,
            suppress_commit,
            local_changes: BTreeMap::new(),
            publication: None,
            row_keys: None,
            heap_ranges: false,
            heap_epoch: None,
            value_hooks,
        }
    }

    pub(crate) fn value_hooks(&self) -> &super::StorageValueHooks {
        &self.value_hooks
    }

    fn inner(&self) -> &cntryl_midge::Transaction {
        self.inner
            .as_ref()
            .expect("transaction is consumed only at commit")
    }

    fn inner_mut(&mut self) -> &mut cntryl_midge::Transaction {
        self.inner
            .as_mut()
            .expect("transaction is consumed only at commit")
    }

    fn expected_value_before_change(
        &self,
        key: &[u8],
    ) -> Result<ExpectedStorageValue, cntryl_midge::MidgeError> {
        if let Some(change) = self.local_changes.get(key) {
            return Ok(change.expected.clone());
        }
        if let Some(change) = self
            .overlay
            .as_ref()
            .and_then(|overlay| overlay.lock().changes.get(key).cloned())
        {
            return Ok(change.expected);
        }
        Ok(self
            .inner()
            .get(key)?
            .map_or(ExpectedStorageValue::Missing, |value| {
                ExpectedStorageValue::Present(value.to_vec())
            }))
    }

    fn record_change(
        &mut self,
        key: Vec<u8>,
        value: Option<Vec<u8>>,
        ttl_seconds: Option<u64>,
        expected: ExpectedStorageValue,
    ) {
        self.local_changes.insert(
            key,
            StorageMutation {
                value,
                ttl_seconds,
                expected,
            },
        );
    }

    ///
    /// # Errors
    /// Returns the native Midge read error, if the transaction read fails.
    pub fn get(&self, key: &[u8]) -> Result<Option<bytes::Bytes>, cntryl_midge::MidgeError> {
        self.inner().get(key)
    }

    ///
    /// # Errors
    /// Returns an error if the native range tombstone cannot be staged.
    pub fn delete_range(
        &mut self,
        start_key: Vec<u8>,
        end_key: Vec<u8>,
    ) -> Result<(), AdapterMutationError> {
        self.inner_mut()
            .delete_range(start_key.clone(), end_key.clone())
            .map_err(AdapterMutationError::Native)?;
        self.heap_ranges |= super::key_encoding::range_may_hold_heap_rows(&start_key, &end_key);
        if self.stage_writes {
            if let Some(overlay) = &self.overlay {
                overlay.lock().ranges.insert((start_key, end_key));
            }
        }
        Ok(())
    }

    ///
    /// # Errors
    /// Returns an error if the mutation cannot be staged or applied.
    pub fn put(
        &mut self,
        key: Vec<u8>,
        value: Vec<u8>,
        ttl_seconds: Option<u64>,
    ) -> Result<(), AdapterMutationError> {
        let row_key = self.prepare_row_mutation(&key)?;
        let expected = if self.stage_writes {
            self.expected_value_before_change(&key)?
        } else {
            ExpectedStorageValue::Untracked
        };
        self.inner_mut()
            .put(key.clone(), value.clone(), ttl_seconds)?;
        self.install_row_mutation(row_key);
        if self.stage_writes {
            self.record_change(key, Some(value), ttl_seconds, expected);
        }
        Ok(())
    }

    ///
    /// # Errors
    /// Returns an error if the mutation cannot be staged or applied.
    pub fn delete(&mut self, key: Vec<u8>) -> Result<(), AdapterMutationError> {
        let row_key = self.prepare_row_mutation(&key)?;
        let expected = if self.stage_writes {
            self.expected_value_before_change(&key)?
        } else {
            ExpectedStorageValue::Untracked
        };
        self.inner_mut().delete(key.clone())?;
        self.install_row_mutation(row_key);
        if self.stage_writes {
            self.record_change(key, None, None, expected);
        }
        Ok(())
    }

    fn prepare_row_mutation(
        &mut self,
        key: &[u8],
    ) -> Result<Option<super::publication::PreparedKey>, CassieError> {
        if !super::key_encoding::is_authoritative_row_key(key) {
            return Ok(None);
        }
        if self.row_keys.is_none() {
            let publication = self.publication.as_ref().ok_or_else(|| {
                CassieError::Unsupported(
                    "authoritative row mutation requires an observed publication owner".to_owned(),
                )
            })?;
            self.row_keys = Some(publication.row_history.key_log()?);
        }
        self.row_keys
            .as_mut()
            .expect("prepared key log")
            .prepare(key)
    }

    fn install_row_mutation(&mut self, key: Option<super::publication::PreparedKey>) {
        if let Some(keys) = &mut self.row_keys {
            keys.install(key);
        }
    }

    ///
    /// # Errors
    /// Returns the native Midge scan error, if the scan cannot be opened.
    pub fn scan(
        &self,
        query: &Query,
    ) -> Result<cntryl_midge::ScanIterator<'_>, cntryl_midge::MidgeError> {
        self.inner().scan(query)
    }

    /// Folds the rows [`Self::scan`] would return, in order, lending each key
    /// and value to `step` for that call only.
    ///
    /// # Errors
    /// Returns the first scan or `step` error.
    pub fn try_fold_scan<A, E: From<cntryl_midge::MidgeError>>(
        &self,
        query: &Query,
        init: A,
        step: impl FnMut(A, &[u8], &[u8]) -> Result<std::ops::ControlFlow<A, A>, E>,
    ) -> Result<A, E> {
        self.inner().try_fold_scan(query, init, step)
    }

    pub fn set_conflict_policy(&mut self, policy: ConflictPolicy) {
        self.inner_mut().set_conflict_policy(policy);
    }

    ///
    /// # Errors
    /// Returns the native Midge assertion error, if the assertion cannot be added.
    pub fn assert_value(
        &mut self,
        key: Vec<u8>,
        expected: Option<Vec<u8>>,
    ) -> Result<(), cntryl_midge::MidgeError> {
        self.inner_mut().assert_value(key, expected)
    }

    pub(crate) fn assert_expected_value(
        &mut self,
        key: Vec<u8>,
        expected: &ExpectedStorageValue,
    ) -> Result<(), cntryl_midge::MidgeError> {
        match expected {
            ExpectedStorageValue::Untracked => Ok(()),
            ExpectedStorageValue::Missing => self.inner_mut().assert_value(key, None),
            ExpectedStorageValue::Present(value) => {
                self.inner_mut().assert_value(key, Some(value.clone()))
            }
        }
    }

    /// # Panics
    /// Panics if the native transaction owner has already been consumed.
    ///
    /// # Errors
    /// Returns the native commit outcome, including an unknown outcome when Midge cannot confirm publication.
    /// Cassie accepts only WAL-backed local `buffered()` and cloud `cloud_async()`;
    /// explicit synchronous, cloud-strict and best-effort requests are rejected.
    pub fn commit(self, options: WriteOptions) -> Result<(), AdapterCommitError> {
        self.commit_inner(
            options,
            #[cfg(feature = "replay-benchmark-observation")]
            None,
        )
    }

    fn commit_inner(
        mut self,
        options: WriteOptions,
        #[cfg(feature = "replay-benchmark-observation")] hash_probe: Option<
            &super::native_metrics::HashCommitProbe,
        >,
    ) -> Result<(), AdapterCommitError> {
        native_commit::require_buffered_policy(options)?;
        let inner = self.inner.take().expect("commit consumes its transaction");
        if self.suppress_commit {
            drop(inner);
            return Ok(());
        }
        if let Some(overlay) = self.overlay {
            if self.stage_writes {
                let mut shared = overlay.lock();
                for (key, mut change) in self.local_changes {
                    if let Some(existing) = shared.changes.get(&key) {
                        change.expected.clone_from(&existing.expected);
                    }
                    shared.changes.insert(key, change);
                }
            }
            drop(inner);
            return Ok(());
        }
        let heap_ranges = self.heap_ranges;
        let submit = || {
            commit_native_transaction(
                inner,
                options,
                #[cfg(feature = "replay-benchmark-observation")]
                hash_probe,
            )
        };
        if let Some(publication) = self.publication {
            if let Some(keys) = self.row_keys {
                publication.publish_rows_current(keys, heap_ranges, || {
                    #[cfg(all(
                        feature = "replay-benchmark-observation",
                        any(test, feature = "storage-test-hooks")
                    ))]
                    {
                        data_policy_test_observer::observe_data_submission(options, submit)
                    }

                    #[cfg(not(all(
                        feature = "replay-benchmark-observation",
                        any(test, feature = "storage-test-hooks")
                    )))]
                    {
                        submit()
                    }
                })
            } else {
                publication.publish_current(heap_ranges, submit)
            }
        } else {
            submit().map_err(AdapterCommitError::Native)
        }
    }

    /// # Panics
    /// Panics if the native transaction owner has already been consumed.
    ///
    /// # Errors
    /// Returns the native Midge rollback error, if rollback fails.
    pub fn rollback(mut self) -> Result<(), cntryl_midge::MidgeError> {
        let inner = self
            .inner
            .take()
            .expect("rollback consumes its transaction");
        if self.overlay.is_some() {
            drop(inner);
            Ok(())
        } else {
            inner.rollback()
        }
    }
}

impl std::ops::Deref for AdapterTransaction {
    type Target = cntryl_midge::Transaction;

    fn deref(&self) -> &Self::Target {
        self.inner()
    }
}

impl Midge {
    pub(super) fn has_active_transactional_ddl_scope(&self) -> bool {
        ACTIVE_STORAGE_SCOPE.with(|current| {
            current
                .borrow()
                .as_ref()
                .is_some_and(|scope| scope.midge_identity == std::ptr::from_ref(self) as usize)
        })
    }

    pub(super) fn has_staged_transactional_ddl_scope(&self) -> bool {
        ACTIVE_STORAGE_SCOPE.with(|current| {
            current.borrow().as_ref().is_some_and(|scope| {
                scope.midge_identity == std::ptr::from_ref(self) as usize && scope.stage_writes
            })
        })
    }

    ///
    /// # Errors
    /// Returns an error if the database family cannot be resolved.
    pub fn enter_transactional_ddl_scope(
        &self,
        database: &str,
        overlay: Arc<Mutex<StorageOverlay>>,
        stage_writes: bool,
    ) -> Result<StorageScopeGuard, CassieError> {
        let family = self.database_family(database)?;
        Ok(StorageScopeGuard::enter(ActiveStorageScope {
            midge_identity: std::ptr::from_ref(self) as usize,
            family_id: family.id(),
            overlay,
            stage_writes,
        }))
    }

    pub(crate) fn begin_adapter_tx(
        &self,
        family_id: cntryl_midge::ColumnFamilyId,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        let publication = self.publication.family(family_id);
        let (mut transaction, epoch) = publication
            .epochs
            .observe(|| self.begin_scoped_adapter_tx(family_id, mode))?;
        // A scope's staged overlay makes this snapshot differ from the epoch.
        if mode == TransactionMode::ReadOnly && transaction.overlay.is_none() {
            transaction.heap_epoch = epoch;
        }
        transaction.publication = Some(publication);
        Ok(transaction)
    }

    /// Pin committed state even when a nested caller has a staged DDL scope.
    /// A repeatable-read command applies its captured own overlay separately.
    pub(super) fn begin_committed_read_adapter_tx(
        &self,
        family_id: cntryl_midge::ColumnFamilyId,
    ) -> Result<AdapterTransaction, CassieError> {
        self.publication.ensure_recovered()?;
        let publication = self.publication.family(family_id);
        let (inner, epoch) = publication.epochs.observe(|| {
            self.engine
                .begin_tx(family_id, TransactionMode::ReadOnly)
                .map_err(CassieError::from)
        })?;
        let mut transaction = AdapterTransaction::raw(inner, self.value_hooks());
        transaction.heap_epoch = epoch;
        transaction.publication = Some(publication);
        Ok(transaction)
    }

    fn begin_scoped_adapter_tx(
        &self,
        family_id: cntryl_midge::ColumnFamilyId,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        self.publication.ensure_recovered()?;
        let active = ACTIVE_STORAGE_SCOPE.with(|current| current.borrow().clone());
        let Some(scope) =
            active.filter(|scope| scope.midge_identity == std::ptr::from_ref(self) as usize)
        else {
            return self
                .engine
                .begin_tx(family_id, mode)
                .map(|inner| AdapterTransaction::raw(inner, self.value_hooks()))
                .map_err(CassieError::from);
        };
        let is_database_family = self
            .database_families
            .read()
            .values()
            .any(|family| family.handle.id() == family_id);
        // The scope stages changes in one database family only. Committed
        // state of another database stays readable (catalog-wide metadata
        // scans visit every family); only a write there is a second database.
        if is_database_family && family_id != scope.family_id && mode != TransactionMode::ReadOnly {
            return Err(CassieError::Unsupported(
                "transactional DDL cannot access multiple databases".to_string(),
            ));
        }
        if family_id != scope.family_id {
            return self
                .engine
                .begin_tx(family_id, mode)
                .map(|inner| AdapterTransaction::raw(inner, self.value_hooks()))
                .map_err(CassieError::from);
        }

        let overlay = scope.overlay.lock();
        let overlay_changes = overlay.changes.clone();
        let overlay_ranges = overlay.ranges.clone();
        let seed_overlay = (!overlay_changes.is_empty() || !overlay_ranges.is_empty())
            && mode == TransactionMode::ReadOnly;
        drop(overlay);
        if !scope.stage_writes && !seed_overlay {
            return self
                .engine
                .begin_tx(family_id, mode)
                .map(|inner| AdapterTransaction::raw(inner, self.value_hooks()))
                .map_err(CassieError::from);
        }

        let mut inner = self
            .engine
            .begin_tx(family_id, TransactionMode::ReadWrite)
            .map_err(CassieError::from)?;
        if scope.stage_writes {
            inner.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        }
        for (start, end) in overlay_ranges {
            inner.delete_range(start, end).map_err(CassieError::from)?;
        }
        for (key, change) in overlay_changes {
            if let Some(value) = change.value {
                inner
                    .put(key, value, change.ttl_seconds)
                    .map_err(CassieError::from)?;
            } else {
                inner.delete(key).map_err(CassieError::from)?;
            }
        }
        Ok(AdapterTransaction::staged(
            inner,
            scope.overlay,
            scope.stage_writes,
            seed_overlay && !scope.stage_writes,
            self.value_hooks(),
        ))
    }

    pub(crate) fn begin_database_adapter_tx(
        &self,
        database: &str,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        let family = self.database_family(database)?;
        self.begin_adapter_tx(family.id(), mode)
    }

    pub(crate) fn begin_raw_database_adapter_tx(
        &self,
        database: &str,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        let family = self.database_family(database)?;
        self.begin_raw_adapter_tx(family.id(), mode)
    }

    pub(super) fn begin_raw_adapter_tx(
        &self,
        family_id: cntryl_midge::ColumnFamilyId,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        self.publication.ensure_recovered()?;
        let inner = self
            .engine
            .begin_tx(family_id, mode)
            .map_err(CassieError::from)?;
        let mut transaction = AdapterTransaction::raw(inner, self.value_hooks());
        transaction.publication = Some(self.publication.family(family_id));
        Ok(transaction)
    }

    ///
    /// # Errors
    /// Returns an error if the requested family transaction cannot be opened.
    pub fn begin_raw_family_adapter_tx(
        &self,
        family: StorageFamily,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        let layout = self.ensure_families_ready()?;
        let family_id = match family {
            StorageFamily::Schema => layout.schema.id(),
            StorageFamily::Temp => layout.temp.id(),
            StorageFamily::Data => self.database_family(&self.default_database)?.id(),
        };
        self.begin_raw_adapter_tx(family_id, mode)
    }

    ///
    /// # Errors
    /// Returns an error if overlay changes cannot be committed.
    pub fn commit_storage_overlay(
        &self,
        database: &str,
        overlay: &StorageOverlay,
    ) -> Result<(), CassieError> {
        if overlay.changes.is_empty() && overlay.ranges.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_raw_database_adapter_tx(database, TransactionMode::ReadWrite)?;
        tx.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        for (start, end) in &overlay.ranges {
            tx.delete_range(start.clone(), end.clone())
                .map_err(CassieError::from)?;
        }
        for (key, change) in &overlay.changes {
            tx.assert_expected_value(key.clone(), &change.expected)
                .map_err(CassieError::from)?;
        }
        for (key, change) in &overlay.changes {
            if let Some(value) = &change.value {
                tx.put(key.clone(), value.clone(), change.ttl_seconds)
                    .map_err(CassieError::from)?;
            } else {
                tx.delete(key.clone()).map_err(CassieError::from)?;
            }
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}

impl Midge {
    pub(super) fn database_names(&self) -> Vec<String> {
        self.database_families.read().keys().cloned().collect()
    }

    pub(super) fn scan_database_families(
        &self,
        prefix: &[u8],
    ) -> Result<Vec<RawStorageEntry>, CassieError> {
        let mut entries = Vec::new();
        for database in self.database_names() {
            let tx = self.begin_database_readonly_tx(&database)?;
            entries.extend(collect_scan(
                tx.scan(&Query::new().prefix(prefix.to_vec().into()))
                    .map_err(CassieError::from)?,
            )?);
        }
        Ok(entries)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn schema_tx(
        &self,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.begin_families_tx(&[StorageFamily::Schema], mode)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn data_tx(&self, mode: TransactionMode) -> Result<cntryl_midge::Transaction, CassieError> {
        self.database_tx(&self.default_database, mode)
    }

    /// Open a transaction against exactly one logical database's physical
    /// column family. Global cf0 and temporary transactions remain separate and
    /// cannot be combined with this transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when the database is absent or its family cannot be
    /// resolved.
    pub fn database_tx(
        &self,
        database: &str,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.ensure_recovered()?;
        let family = self.database_family(database)?;
        self.open_native_transaction(family.id(), mode)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn temp_tx(&self, mode: TransactionMode) -> Result<cntryl_midge::Transaction, CassieError> {
        self.begin_families_tx(&[StorageFamily::Temp], mode)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn default_tx(
        &self,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.transaction_by_name(DEFAULT_FAMILY_NAME, mode)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn begin_families_tx(
        &self,
        families: &[StorageFamily],
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        let scope = FamilyScope::for_families(families)?;
        let family = scope.family().ok_or_else(|| {
            CassieError::Unsupported(
                "transactions currently support exactly one storage family".to_string(),
            )
        })?;

        self.transaction(family, mode)
    }

    pub(crate) fn database_tx_for_collection(
        &self,
        collection: &str,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        let canonical = self.canonical_collection_name(collection);
        let database =
            relation_database_name(&canonical).unwrap_or_else(|| self.default_database.clone());
        let family = self.database_family(&database)?;
        self.begin_adapter_tx(family.id(), mode)
    }

    pub(super) fn database_tx_for_namespace(
        &self,
        namespace: &str,
        mode: TransactionMode,
    ) -> Result<AdapterTransaction, CassieError> {
        let canonical = self.canonical_namespace_name(namespace);
        let database =
            schema_database_name(&canonical).unwrap_or_else(|| self.default_database.clone());
        let family = self.database_family(&database)?;
        self.begin_adapter_tx(family.id(), mode)
    }

    pub(super) fn begin_namespace_rw_tx(
        &self,
        namespace: &str,
    ) -> Result<AdapterTransaction, CassieError> {
        let canonical = self.canonical_namespace_name(namespace);
        let database =
            schema_database_name(&canonical).unwrap_or_else(|| self.default_database.clone());
        let family = self.database_family(&database)?;
        let mut tx = self.begin_adapter_tx(family.id(), TransactionMode::ReadWrite)?;
        tx.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        Ok(tx)
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    #[must_use]
    pub fn take_collection_flush_family_for_test() -> Option<u32> {
        COLLECTION_FLUSH_FAMILY.take()
    }

    ///
    /// # Errors
    /// Returns an error if the collection data family cannot be flushed.
    pub fn flush_data_family_for_collection(&self, collection: &str) -> Result<(), CassieError> {
        let canonical = self.canonical_collection_name(collection);
        let database =
            relation_database_name(&canonical).unwrap_or_else(|| self.default_database.clone());
        let family = self.database_family(&database)?;
        #[cfg(any(test, feature = "storage-test-hooks"))]
        COLLECTION_FLUSH_FAMILY.set(Some(family.id()));
        self.engine.flush_cf(&family).map_err(CassieError::from)
    }

    pub(super) fn transaction(
        &self,
        family: StorageFamily,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.ensure_recovered()?;
        let layout = self.ensure_families_ready()?;
        match family {
            StorageFamily::Schema => self.open_native_transaction(layout.schema.id(), mode),
            StorageFamily::Data => self.database_tx(&self.default_database, mode),
            StorageFamily::Temp => self.open_native_transaction(layout.temp.id(), mode),
        }
    }

    pub(super) fn transaction_by_name(
        &self,
        family: &str,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.ensure_recovered()?;
        let Some(cf) = self.engine.get_column_family(family) else {
            return Err(CassieError::StorageMissingFamily(format!(
                "required column family '{family}' is missing"
            )));
        };

        self.open_native_transaction(cf.id(), mode)
    }

    fn open_native_transaction(
        &self,
        family: cntryl_midge::ColumnFamilyId,
        mode: TransactionMode,
    ) -> Result<cntryl_midge::Transaction, CassieError> {
        self.publication.open_native(family, mode, || {
            self.publication.ensure_recovered()?;
            self.engine
                .begin_tx(family, mode)
                .map_err(CassieError::from)
        })
    }

    pub(super) fn get_or_create_family(
        &self,
        family: StorageFamily,
    ) -> Result<ColumnFamilyHandle, CassieError> {
        let name = family.name();
        if let Some(existing) = self.engine.get_column_family(name) {
            return Ok(existing);
        }

        self.publication.ensure_recovered()?;
        self.publication
            .observe_native(self.engine.create_column_family(name))
            .map_err(CassieError::from)
    }

    pub(super) fn begin_schema_readonly_tx(&self) -> Result<AdapterTransaction, CassieError> {
        let layout = self.ensure_families_ready()?;
        self.begin_adapter_tx(layout.schema.id(), TransactionMode::ReadOnly)
    }

    pub(super) fn begin_schema_rw_tx(&self) -> Result<AdapterTransaction, CassieError> {
        let layout = self.ensure_families_ready()?;
        let mut tx = self.begin_adapter_tx(layout.schema.id(), TransactionMode::ReadWrite)?;
        tx.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        Ok(tx)
    }

    pub(super) fn begin_data_readonly_tx_for(
        &self,
        collection: &str,
    ) -> Result<super::DataReadTransaction, CassieError> {
        let canonical = self.canonical_collection_name(collection);
        let database =
            relation_database_name(&canonical).unwrap_or_else(|| self.default_database.clone());
        self.begin_database_readonly_tx(&database)
    }

    pub(super) fn begin_database_readonly_tx(
        &self,
        database: &str,
    ) -> Result<super::DataReadTransaction, CassieError> {
        if let Some(tx) = self.statement_data_read(database) {
            return Ok(tx);
        }
        let family = self.database_family(database)?;
        self.begin_adapter_tx(family.id(), TransactionMode::ReadOnly)
            .map(super::DataReadTransaction::fresh)
    }

    pub(super) fn begin_family_readonly_tx(
        &self,
        family: StorageFamily,
    ) -> Result<super::DataReadTransaction, CassieError> {
        if family == StorageFamily::Data {
            return self.begin_database_readonly_tx(&self.default_database);
        }
        self.publication.ensure_recovered()?;
        self.transaction(family, TransactionMode::ReadOnly)
            .map(|inner| AdapterTransaction::raw(inner, self.value_hooks()))
            .map(super::DataReadTransaction::fresh)
    }

    pub(super) fn begin_named_readonly_tx(
        &self,
        family: &str,
    ) -> Result<super::DataReadTransaction, CassieError> {
        let cf = self.engine.get_column_family(family).ok_or_else(|| {
            CassieError::StorageMissingFamily(format!(
                "required column family '{family}' is missing"
            ))
        })?;
        if let Some(tx) = self.statement_data_read_for_family(cf.id()) {
            return Ok(tx);
        }
        self.publication.ensure_recovered()?;
        self.begin_adapter_tx(cf.id(), TransactionMode::ReadOnly)
            .map(super::DataReadTransaction::fresh)
    }

    pub(super) fn begin_data_rw_tx_for(
        &self,
        collection: &str,
    ) -> Result<AdapterTransaction, CassieError> {
        let canonical = self.canonical_collection_name(collection);
        let database =
            relation_database_name(&canonical).unwrap_or_else(|| self.default_database.clone());
        let family = self.database_family(&database)?;
        self.begin_data_rw_tx(family.id())
    }

    pub(super) fn begin_data_rw_tx(
        &self,
        family_id: cntryl_midge::ColumnFamilyId,
    ) -> Result<AdapterTransaction, CassieError> {
        let mut tx = self.begin_adapter_tx(family_id, TransactionMode::ReadWrite)?;
        tx.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
        Ok(tx)
    }
}

#[cfg(test)]
#[path = "transactions/snapshot_proofs.rs"]
mod snapshot_proofs;

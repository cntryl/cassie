//! A transactional DDL scope's staged changes, range deletions and sequence
//! cursors, before COMMIT applies them to storage, and the thread's active
//! scope.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use parking_lot::Mutex;

use super::row_reads::RowRead;
use super::sequence_owner;
use super::{CassieError, ConflictPolicy, Midge, TransactionMode};
use crate::adapter::error::StorageRetryKind;
use crate::catalog::{
    canonical_relation_name, is_system_schema, parse_name, ParsedName, SequenceOwner,
};

#[derive(Debug, Clone, Default)]
pub struct StorageOverlay {
    pub(crate) changes: BTreeMap<Vec<u8>, StorageMutation>,
    pub(crate) ranges: BTreeSet<(Vec<u8>, Vec<u8>)>,
    pub(super) sequence_cursors: Arc<sequence_owner::SequenceOwner>,
    pub(super) sequence_epochs: Option<Arc<sequence_owner::EpochSelections>>,
    pub(super) sequence_fork: Option<Arc<sequence_owner::SequenceForkLease>>,
    /// New owners of sequences a rename touched, by key, with the sequence
    /// identity they are meant for.
    pub(super) sequence_owners: BTreeMap<Vec<u8>, (u64, SequenceOwner)>,
    /// Published sequences that this transaction restarted or renamed. They
    /// are allocated from the staged cursor until COMMIT publishes it (#1302).
    pub(super) staged_cursor_sequences: std::collections::BTreeSet<u64>,
    /// The part of `ranges` that a pending `TRUNCATE` deletes (#2598).
    pub(super) truncated_ranges: BTreeSet<(Vec<u8>, Vec<u8>)>,
    /// Write generation of each table a pending `TRUNCATE` cleared (#1921).
    pub(super) truncate_generations: BTreeMap<String, u64>,
    /// Storage identity of each table a pending `TRUNCATE` cleared (#2011).
    pub(super) truncated_relations: BTreeSet<u64>,
    /// State of each table whose rows a pending schema change read (#2783).
    pub(super) row_reads: BTreeMap<String, RowRead>,
    /// The materialized views that this transaction built, by their creation
    /// time, with the truncation mark from before they read their sources.
    pub(super) built_views: BTreeMap<u64, u64>,
}

impl PartialEq for StorageOverlay {
    fn eq(&self, other: &Self) -> bool {
        self.changes == other.changes
            && self.ranges == other.ranges
            && self.truncated_ranges == other.truncated_ranges
            && self.staged_cursor_sequences == other.staged_cursor_sequences
            && self.sequence_owners == other.sequence_owners
            && self.truncate_generations == other.truncate_generations
            && self.truncated_relations == other.truncated_relations
            && self.row_reads == other.row_reads
            && self.built_views == other.built_views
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

    /// Stages the deletion of every row and index entry of a truncated table.
    pub fn stage_truncate(&mut self, ranges: Vec<(Vec<u8>, Vec<u8>)>) {
        self.truncated_ranges.extend(ranges.iter().cloned());
        self.stage_ranges(ranges);
    }

    /// Routes later allocations of a restarted or renamed published sequence
    /// through the transaction's staged cursor instead of the native,
    /// non-transactional one.
    pub fn stage_sequence_cursor(&mut self, object_id: u64) {
        self.staged_cursor_sequences.insert(object_id);
    }

    #[must_use]
    pub fn schema_write_collections(&self) -> Vec<String> {
        let prefix = Midge::schema_collection_prefix();
        self.changes
            .keys()
            .filter_map(|key| crate::adapter::key_encoding::utf8_suffix_after_prefix(key, &prefix))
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
pub(super) struct ActiveStorageScope {
    pub(super) midge_identity: usize,
    pub(super) family_id: cntryl_midge::ColumnFamilyId,
    pub(super) overlay: Arc<Mutex<StorageOverlay>>,
    pub(super) stage_writes: bool,
}

thread_local! {
    pub(super) static ACTIVE_STORAGE_SCOPE: RefCell<Option<ActiveStorageScope>> = const { RefCell::new(None) };
}

pub struct StorageScopeGuard {
    previous: Option<ActiveStorageScope>,
    _thread: PhantomData<Rc<()>>,
}

impl StorageScopeGuard {
    pub(super) fn enter(scope: ActiveStorageScope) -> Self {
        let previous = ACTIVE_STORAGE_SCOPE.with(|current| current.replace(Some(scope)));
        Self {
            previous,
            _thread: PhantomData,
        }
    }
}

impl Midge {
    /// Runs `operation` with writes that take effect at once, as those of a DML
    /// statement do, also within a DDL statement of a transaction. It still
    /// reads what the transaction has staged.
    pub(crate) fn with_immediate_writes<T>(&self, operation: impl FnOnce() -> T) -> T {
        let _scope = self
            .has_staged_transactional_ddl_scope()
            .then(|| ACTIVE_STORAGE_SCOPE.with(|current| current.borrow().clone()))
            .flatten()
            .map(|scope| {
                StorageScopeGuard::enter(ActiveStorageScope {
                    stage_writes: false,
                    ..scope
                })
            });
        operation()
    }
}

impl Drop for StorageScopeGuard {
    fn drop(&mut self) {
        ACTIVE_STORAGE_SCOPE.with(|current| current.replace(self.previous.take()));
    }
}

impl Midge {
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
        let (_, publication) = self.data_epoch_publication(database)?;
        let _epoch_write = overlay
            .advances_data_epoch()
            .then(|| publication.lock_data_epoch_write())
            .transpose()?;
        let commit = || {
            let mut tx =
                self.begin_raw_database_adapter_tx(database, TransactionMode::ReadWrite)?;
            tx.set_conflict_policy(ConflictPolicy::AbortOnWriteConflict);
            if overlay.changes_sequences() {
                self.reset_reserved_sequence_values();
            }
            overlay.apply_to_transaction(&mut tx)?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        };
        match commit() {
            // Another commit finished meanwhile. The expected values decide
            // whether it matters, and none can get between a second time.
            Err(error) if error.storage_retry_kind() == Some(StorageRetryKind::WriteConflict) => {
                let _publications = publication.lock_publications()?;
                commit()
            }
            result => result,
        }
    }
}

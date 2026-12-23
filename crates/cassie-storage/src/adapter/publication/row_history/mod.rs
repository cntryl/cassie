//! Confirmed point mutations retained only for active RR write snapshots.
//!
//! The changed keys of a commit are listed within a memory budget. A commit
//! whose keys do not fit is remembered by the tables it changed instead, so
//! an older RR writer of such a table fails even if its own row is unchanged,
//! and no write is refused for what other transactions need to know.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::sync::Arc;

use parking_lot::Mutex;

use super::{AdapterCommitError, CassieError, DatabasePublication};
use crate::adapter::key_encoding::{row_table, RowTable};
use crate::adapter::QueryMemoryReservation;
use cassie_core::request::accounted::allocation::{grow_vec, try_reserve_vec};
use cassie_core::request::{MemoryBudgetError, RequestMemory};

pub(in crate::adapter) struct RowHistory {
    state: Mutex<HistoryState>,
}

struct HistoryState {
    sequence: u64,
    next_registration: u64,
    active: Vec<Capture>,
    entries: Vec<Entry>,
    /// The latest commit to change each table without listing its keys.
    tables: BTreeMap<RowTable, u64>,
    budget: usize,
    aggregate: RequestMemory,
    admission: Option<QueryMemoryReservation>,
    active_memory: Option<QueryMemoryReservation>,
    entries_memory: Option<QueryMemoryReservation>,
}

struct Capture {
    id: u64,
    sequence: u64,
}

struct Entry {
    key: OwnedKey,
    sequence: u64,
}

struct OwnedKey {
    value: Vec<u8>,
    _memory: QueryMemoryReservation,
}

/// What one write transaction changed.
pub(in crate::adapter) struct MutationKeys {
    tables: Vec<RowTable>,
    /// Every changed key, or `None` once they did not fit the budget.
    listed: Option<ListedKeys>,
}

struct ListedKeys {
    values: Vec<OwnedKey>,
    memory: QueryMemoryReservation,
}

pub(in crate::adapter) struct PreparedKey {
    table: RowTable,
    key: Option<OwnedKey>,
}

pub struct RetainedRowHistory {
    publication: Arc<DatabasePublication>,
    id: u64,
    sequence: u64,
    _memory: QueryMemoryReservation,
}

impl std::fmt::Debug for RetainedRowHistory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RetainedRowHistory")
            .finish_non_exhaustive()
    }
}

impl RowHistory {
    pub(in crate::adapter) fn new(budget: usize, aggregate: &RequestMemory) -> Self {
        Self {
            state: Mutex::new(HistoryState {
                sequence: 0,
                next_registration: 0,
                active: Vec::new(),
                entries: Vec::new(),
                tables: BTreeMap::new(),
                budget,
                aggregate: aggregate.clone(),
                admission: None,
                active_memory: None,
                entries_memory: None,
            }),
        }
    }

    pub(in crate::adapter) fn key_log(&self) -> MutationKeys {
        let mut state = self.state.lock();
        let memory = state.admit_header().ok().and_then(|()| {
            let admission = state.admission.as_ref()?;
            admission.try_sibling(0).ok()
        });
        MutationKeys {
            tables: Vec::new(),
            listed: memory.map(|memory| ListedKeys {
                values: Vec::new(),
                memory,
            }),
        }
    }

    pub(in crate::adapter) fn register(
        publication: &Arc<DatabasePublication>,
    ) -> Result<Arc<RetainedRowHistory>, CassieError> {
        let mut state = publication.row_history.state.lock();
        state.admit_header()?;
        let id = state
            .next_registration
            .checked_add(1)
            .ok_or_else(sequence_exhausted)?;
        let memory = state
            .admission
            .as_ref()
            .expect("admitted history header")
            .try_sibling(size_of::<RetainedRowHistory>() + 2 * size_of::<usize>())?;
        let HistoryState {
            active,
            active_memory,
            ..
        } = &mut *state;
        grow_vec(
            active,
            1,
            active_memory
                .as_mut()
                .expect("admitted registration directory"),
        )?;
        let sequence = state.sequence;
        let owner = Arc::new(RetainedRowHistory {
            publication: Arc::clone(publication),
            id,
            sequence,
            _memory: memory,
        });
        state.active.push(Capture { id, sequence });
        state.next_registration = id;
        Ok(owner)
    }

    pub(in crate::adapter) fn publish(
        &self,
        mut keys: MutationKeys,
        operation: impl FnOnce() -> Result<(), cntryl_midge::MidgeError>,
    ) -> Result<(), AdapterCommitError> {
        if !keys.has_keys() {
            return operation().map_err(AdapterCommitError::Native);
        }
        let mut state = self.state.lock();
        let sequence = state
            .sequence
            .checked_add(1)
            .ok_or_else(|| AdapterCommitError::Cassie(sequence_exhausted()))?;
        let is_watched = !state.active.is_empty();
        if is_watched {
            if let Some(listed) = &mut keys.listed {
                listed.sort();
                if state.make_room(&listed.values).is_err() {
                    keys.listed = None;
                }
            }
        }
        operation().map_err(AdapterCommitError::Native)?;
        state.sequence = sequence;
        if is_watched {
            if let Some(listed) = keys.listed {
                state.install(listed.values, sequence);
            } else {
                for table in keys.tables {
                    state.tables.insert(table, sequence);
                }
            }
        }
        Ok(())
    }
}

impl HistoryState {
    fn admit_header(&mut self) -> Result<(), CassieError> {
        if self.admission.is_none() {
            let header_bytes = size_of::<RowHistory>() + size_of::<[usize; 8]>();
            if header_bytes > self.budget {
                return Err(MemoryBudgetError {
                    budget: self.budget,
                    requested: header_bytes,
                }
                .into());
            }
            // The child and every sibling lease charge the coordinator's aggregate.
            let admission = RequestMemory::with_shared_budget(self.budget, &self.aggregate)
                .reserve(header_bytes)?;
            self.active_memory = Some(admission.try_sibling(0)?);
            self.entries_memory = Some(admission.try_sibling(0)?);
            self.admission = Some(admission);
        }
        Ok(())
    }

    /// Admits the entries that `keys`, sorted and distinct, would add.
    fn make_room(&mut self, keys: &[OwnedKey]) -> Result<(), CassieError> {
        let added = keys
            .iter()
            .filter(|key| self.position(&key.value).is_err())
            .count();
        let memory = self
            .entries_memory
            .as_mut()
            .expect("admitted history directory");
        grow_vec(&mut self.entries, added, memory)?;
        Ok(())
    }

    /// Records `keys`, which [`Self::make_room`] admitted, at `sequence`.
    fn install(&mut self, keys: Vec<OwnedKey>, sequence: u64) {
        let known = self.entries.len();
        for key in keys {
            let position =
                self.entries[..known].binary_search_by(|entry| entry.key.value.cmp(&key.value));
            match position {
                Ok(index) => self.entries[index].sequence = sequence,
                Err(_) => self.entries.push(Entry { key, sequence }),
            }
        }
        if self.entries.len() > known {
            self.entries
                .sort_unstable_by(|left, right| left.key.value.cmp(&right.key.value));
        }
    }

    fn position(&self, key: &[u8]) -> Result<usize, usize> {
        self.entries
            .binary_search_by(|entry| entry.key.value.as_slice().cmp(key))
    }

    /// The latest commit that changed `key`, or may have.
    fn last_change(&self, key: &[u8]) -> Option<u64> {
        let listed = self.position(key).ok();
        let listed = listed.map(|index| self.entries[index].sequence);
        listed.max(self.tables.get(&row_table(key)).copied())
    }

    fn prune(&mut self) {
        if let Some(oldest) = self.active.iter().map(|capture| capture.sequence).min() {
            self.entries.retain(|entry| entry.sequence > oldest);
            self.tables.retain(|_, sequence| *sequence > oldest);
        } else {
            self.tables = BTreeMap::new();
            self.entries = Vec::new();
            self.entries_memory
                .as_mut()
                .expect("admitted history directory")
                .shrink_to(0);
            self.active = Vec::new();
            self.active_memory
                .as_mut()
                .expect("admitted registration directory")
                .shrink_to(0);
        }
    }
}

impl ListedKeys {
    fn admit(&mut self, key: &[u8]) -> Result<OwnedKey, CassieError> {
        let (mut value, memory) = try_reserve_vec(key.len(), &self.memory)?;
        value.extend_from_slice(key);
        grow_vec(&mut self.values, 1, &mut self.memory)?;
        Ok(OwnedKey {
            value,
            _memory: memory,
        })
    }

    fn sort(&mut self) {
        self.values
            .sort_unstable_by(|left, right| left.value.cmp(&right.value));
        self.values
            .dedup_by(|later, earlier| later.value == earlier.value);
    }
}

impl MutationKeys {
    /// The heap changes these keys publish, plus a family-wide change for
    /// `heap_ranges`. A heap key without a relation, or a legacy document,
    /// which carries only its collection's name, may belong to any relation.
    /// Column-store rows change no heap scan.
    pub(in crate::adapter) fn heap_changes(
        &self,
        heap_ranges: bool,
    ) -> impl Iterator<Item = super::HeapChange> + '_ {
        self.tables
            .iter()
            .filter_map(|table| match table {
                RowTable::Heap(relation) => Some(super::HeapChange::Relation(*relation)),
                RowTable::Unknown => Some(super::HeapChange::Family),
                RowTable::ColumnStore(_) => None,
            })
            .chain(heap_ranges.then_some(super::HeapChange::Family))
    }

    pub(in crate::adapter) fn has_keys(&self) -> bool {
        !self.tables.is_empty()
    }

    /// Copies `key` for [`Self::install`], which records it once the native
    /// transaction has accepted its write.
    pub(in crate::adapter) fn prepare(&mut self, key: &[u8]) -> PreparedKey {
        let table = row_table(key);
        let Some(listed) = &mut self.listed else {
            return PreparedKey { table, key: None };
        };
        let is_repeated = listed.values.last().is_some_and(|last| last.value == key);
        let admitted = (!is_repeated).then(|| listed.admit(key)).transpose();
        PreparedKey {
            table,
            key: admitted.unwrap_or_else(|_| {
                self.listed = None;
                None
            }),
        }
    }

    pub(in crate::adapter) fn install(&mut self, prepared: PreparedKey) {
        if !self.tables.contains(&prepared.table) {
            self.tables.push(prepared.table);
        }
        if let Some((listed, key)) = self.listed.as_mut().zip(prepared.key) {
            listed.values.push(key);
        }
    }
}

impl RetainedRowHistory {
    ///
    /// # Errors
    /// Returns an error if row identity cannot be read or a concurrent row change is detected.
    pub fn check_row(
        &self,
        midge: &crate::adapter::Midge,
        database: &str,
        row: (&str, u64, &str),
        controls: &crate::adapter::StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        let (collection, relation_id, id) = row;
        let (keys, _memory) = crate::adapter::transactions::admitted_row_keys(
            midge,
            database,
            collection,
            relation_id,
            id,
            controls,
        )?;
        self.check_keys(keys.iter().map(Vec::as_slice), controls)
    }

    ///
    /// # Errors
    /// Returns an error if publication waiting is interrupted or a concurrent row change is detected.
    pub fn check_keys<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a [u8]>,
        controls: &crate::adapter::StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        self.publication
            .with_operation(controls, || self.check_keys_locked(keys))
    }

    fn check_keys_locked<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<(), CassieError> {
        let state = self.publication.row_history.state.lock();
        for key in keys {
            if state
                .last_change(key)
                .is_some_and(|changed| changed > self.sequence)
            {
                return Err(CassieError::Transaction {
                    kind: crate::adapter::TransactionErrorKind::SerializationFailure,
                    message: "could not serialize access due to concurrent row update".to_owned(),
                });
            }
        }
        Ok(())
    }
}

impl Drop for RetainedRowHistory {
    fn drop(&mut self) {
        // Never acquire the publication gate from Drop: commit owns state until
        // confirmation, and no retained owner is stored inside that state.
        #[cfg(test)]
        tests::observe_retirement();
        let mut state = self.publication.row_history.state.lock();
        state.active.retain(|capture| capture.id != self.id);
        state.prune();
    }
}

fn sequence_exhausted() -> CassieError {
    CassieError::ResourceLimit("REPEATABLE READ row-history sequence exhausted".to_owned())
}

#[cfg(test)]
mod tests;

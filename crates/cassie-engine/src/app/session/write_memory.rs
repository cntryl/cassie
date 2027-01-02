//! Retained transaction write directories and their copy-on-write ownership.
//!
//! A collection-directory entry owns the key and Arc slot. The shared rows own
//! their own reservation, so sharing their Arc adds no payload bytes.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::ops::Deref;
use std::sync::Arc;

use super::{CassieSession, CollectionChanges, SharedTransactionWrites, TransactionRowChange};
use crate::midge::adapter::PublicationControlScope;
use cassie_runtime::CassieError;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

#[derive(Debug)]
pub(crate) struct WriteMap<V> {
    entries: BTreeMap<String, V>,
    memory: Option<QueryMemoryReservation>,
}

impl<V> Default for WriteMap<V> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            memory: None,
        }
    }
}

impl<V> Deref for WriteMap<V> {
    type Target = BTreeMap<String, V>;

    fn deref(&self) -> &Self::Target {
        self.entries()
    }
}

/// Bounds the retained nodes, including spare capacity from splits and deletions.
fn map_directory_bytes<V>(entries: usize) -> Result<usize, CassieError> {
    Ok(
        cassie_core::request::accounted::json::retained_btree_directory_bytes(
            entries,
            size_of::<String>() + size_of::<V>(),
        )?,
    )
}

const fn map_node_bytes<V>() -> usize {
    11 * (size_of::<String>() + size_of::<V>()) + 16 * size_of::<usize>()
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("transaction write memory accounting overflow".to_owned())
}

impl<V> WriteMap<V> {
    pub(super) const fn entries(&self) -> &BTreeMap<String, V> {
        &self.entries
    }

    pub(super) fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries.get_mut(key)
    }
}

impl<V: Clone> WriteMap<V> {
    /// Pre-admits the private directory that the clone will own.
    pub(super) fn make_mut<'a>(
        owner: &'a mut Arc<Self>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<&'a mut Self, CassieError> {
        if Arc::get_mut(owner).is_none() {
            let (memory, entries) = if owner.is_empty() {
                (None, BTreeMap::new())
            } else {
                let inline = size_of::<Self>() + 2 * size_of::<usize>();
                let directory = map_directory_bytes::<V>(owner.entries.len())?;
                let bytes = owner.entries.keys().try_fold(
                    inline.checked_add(directory).ok_or_else(overflow)?,
                    |total, key| total.checked_add(key.len()).ok_or_else(overflow),
                )?;
                let memory = match (controls, owner.memory.as_ref()) {
                    (Some(controls), _) => Some(controls.reserve_query_memory(bytes)?),
                    (None, Some(old)) => Some(old.try_sibling(bytes)?),
                    (None, None) => None,
                };
                (memory, owner.entries.clone())
            };
            *owner = Arc::new(Self { entries, memory });
        }
        Ok(Arc::get_mut(owner).expect("private write map"))
    }

    /// Adds a key that the map does not have yet.
    fn insert_new(
        &mut self,
        key: String,
        value: V,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        let split = self.split_bytes();
        let directory = self.new_key_bytes(key.capacity())?;
        self.reserve(directory.checked_add(split).ok_or_else(overflow)?, controls)?;
        self.entries.insert(key, value);
        self.release(split);
        Ok(())
    }

    pub(super) fn remove(&mut self, key: &str) -> Result<(), CassieError> {
        let Some((stored, _)) = self.entries.get_key_value(key) else {
            return Ok(());
        };
        let removed = stored.capacity();
        let old = map_directory_bytes::<V>(self.entries.len())?;
        let remaining = map_directory_bytes::<V>(self.entries.len() - 1)?;
        let released = removed.checked_add(old - remaining).ok_or_else(overflow)?;
        drop(self.entries.remove_entry(key));
        self.release(released);
        Ok(())
    }

    pub(super) fn rename_key(
        &mut self,
        current: &str,
        next: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Option<V>, CassieError> {
        let Some((previous, _)) = self.entries.get_key_value(current) else {
            return Ok(None);
        };
        let previous_capacity = previous.capacity();
        let existing_target = current != next && self.entries.contains_key(next);
        let split = self.split_bytes();
        self.reserve(
            next.len().checked_add(split).ok_or_else(overflow)?,
            controls,
        )?;
        let (_, value) = self.entries.remove_entry(current).expect("known key");
        let replaced = self.entries.insert(next.to_owned(), value);
        let obsolete_key = if existing_target { next.len() } else { 0 };
        self.release(
            previous_capacity
                .saturating_add(obsolete_key)
                .saturating_add(split),
        );
        Ok(replaced)
    }

    fn new_key_bytes(&self, key: usize) -> Result<usize, CassieError> {
        let len = self.entries.len();
        let current = if len == 0 && self.memory.is_none() {
            0
        } else {
            map_directory_bytes::<V>(len)?
        };
        let next = map_directory_bytes::<V>(len.checked_add(1).ok_or_else(overflow)?)?;
        key.checked_add(next - current).ok_or_else(overflow)
    }

    fn split_bytes(&self) -> usize {
        // An in-progress root promotion can briefly own one unoccupied node
        // in addition to the steady minimum-occupancy envelope.
        if self.entries.len() >= 11 {
            map_node_bytes::<V>()
        } else {
            0
        }
    }

    fn reserve(
        &mut self,
        bytes: usize,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        if let Some(memory) = self.memory.as_mut() {
            memory.try_grow(bytes)?;
        } else if let Some(controls) = controls {
            let initial = size_of::<Self>() + 2 * size_of::<usize>();
            self.memory = Some(
                controls.reserve_query_memory(initial.checked_add(bytes).ok_or_else(overflow)?)?,
            );
        }
        Ok(())
    }

    fn release(&mut self, bytes: usize) {
        if let Some(memory) = self.memory.as_mut() {
            memory.shrink_to(memory.bytes().saturating_sub(bytes));
        }
    }
}

pub(super) fn controls() -> Option<QueryExecutionControls> {
    PublicationControlScope::current_query_controls()
}

impl CassieSession {
    pub(super) fn stage_row_change(
        &self,
        collection: &str,
        id: String,
        change: TransactionRowChange,
    ) -> Result<(), CassieError> {
        self.ensure_transaction_writable()?;
        self.preflight_transaction_collections(&[collection.to_owned()])?;
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        let controls = controls();
        self.rows_to_stage(&mut transaction, collection, controls.as_ref())?
            .insert(id, change, controls.as_ref())
    }

    pub(crate) fn stage_document_write_owned(
        &self,
        collection: &str,
        id: String,
        payload: serde_json::Value,
    ) -> Result<(), CassieError> {
        self.ensure_transaction_writable()?;
        self.preflight_transaction_collections(&[collection.to_owned()])?;
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        let controls = controls();
        self.rows_to_stage(&mut transaction, collection, controls.as_ref())?
            .insert_owned(id, payload, controls.as_ref())
    }

    /// Stages a new row that an `INSERT ... ON CONFLICT` proposes.
    pub(crate) fn stage_proposed_row(
        &self,
        collection: &str,
        id: String,
        payload: &serde_json::Value,
    ) -> Result<(), CassieError> {
        self.ensure_transaction_writable()?;
        self.preflight_transaction_collections(&[collection.to_owned()])?;
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        let controls = controls();
        self.rows_to_stage(&mut transaction, collection, controls.as_ref())?
            .insert_proposal(id, payload, controls.as_ref())
    }

    pub(crate) fn remove_document_change(
        &self,
        collection: &str,
        id: &str,
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        remove_row(&mut transaction.writes, collection, id, controls().as_ref())
    }
}

/// This version's own rows of `collection`, ready to change.
pub(super) fn staged_rows<'a>(
    writes: &'a mut SharedTransactionWrites,
    collection: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<&'a mut CollectionChanges, CassieError> {
    let writes = WriteMap::make_mut(writes, controls)?;
    if !writes.contains_key(collection) {
        writes.insert_new(collection.to_owned(), Arc::default(), controls)?;
    }
    let rows = writes.get_mut(collection).expect("staged collection");
    CollectionChanges::make_mut(rows, controls)
}

pub(super) fn remove_row(
    writes: &mut SharedTransactionWrites,
    collection: &str,
    id: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    let Some(rows) = writes.get(collection).filter(|rows| rows.contains_key(id)) else {
        return Ok(());
    };
    if rows.len() == 1 {
        return WriteMap::make_mut(writes, controls)?.remove(collection);
    }
    staged_rows(writes, collection, controls)?.remove(id)
}

pub(super) fn without_collection(
    writes: &SharedTransactionWrites,
    collection: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<SharedTransactionWrites, CassieError> {
    let matches = |name: &str| crate::catalog::name_matches(name, collection);
    if !writes.keys().any(|name| matches(name)) {
        return Ok(Arc::clone(writes));
    }
    if writes.keys().all(|name| matches(name)) {
        return Ok(SharedTransactionWrites::default());
    }
    let mut filtered = Arc::clone(writes);
    let directory = WriteMap::make_mut(&mut filtered, controls)?;
    for name in writes.keys().filter(|name| matches(name)) {
        directory.remove(name)?;
    }
    Ok(filtered)
}

pub(super) fn rename_collection(
    writes: &mut SharedTransactionWrites,
    current: &str,
    next: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    if current == next || !writes.contains_key(current) {
        return Ok(());
    }
    let replaced = WriteMap::make_mut(writes, controls)?.rename_key(current, next, controls)?;
    if let Some(replaced) = replaced {
        staged_rows(writes, next, controls)?.copy_missing_rows_from(&replaced, controls)?;
    }
    Ok(())
}

pub(super) fn rename_column(
    writes: &mut SharedTransactionWrites,
    collection: &str,
    current: &str,
    next: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    let matching: Vec<_> = writes
        .keys()
        .filter(|name| crate::catalog::name_matches(name, collection))
        .cloned()
        .collect();
    if matching.is_empty() {
        return Ok(());
    }
    let mut updated = writes.clone();
    let root = WriteMap::make_mut(&mut updated, controls)?;
    for name in matching {
        let rows = root.get_mut(&name).expect("matched collection");
        *rows = Arc::new(rows.with_renamed_column(current, next, controls)?);
    }
    *writes = updated;
    Ok(())
}

pub(super) fn reserve_default_clone(
    controls: &QueryExecutionControls,
    payload: &serde_json::Value,
    field: &str,
    default_value: &serde_json::Value,
) -> Result<QueryMemoryReservation, CassieError> {
    use cassie_runtime::accounted::json::{JSON_MAP_ENTRY_BYTES, retained_bytes};
    let payload_bytes = retained_bytes(payload)?;
    let default_bytes = retained_bytes(default_value)?;
    let bytes = payload_bytes
        .checked_add(default_bytes)
        .and_then(|bytes| bytes.checked_add(JSON_MAP_ENTRY_BYTES))
        .and_then(|bytes| bytes.checked_add(field.len()))
        .ok_or_else(overflow)?;
    controls.reserve_query_memory(bytes)
}

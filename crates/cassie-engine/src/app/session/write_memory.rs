//! Retained transaction write directories and their copy-on-write ownership.
//!
//! A collection-directory entry owns the key and Arc slot. The shared row map
//! owns its own reservation, so sharing its Arc adds no payload bytes.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::ops::Deref;
use std::sync::Arc;

use super::{CassieSession, SharedTransactionWrites, TransactionRowChange};
use crate::midge::adapter::PublicationControlScope;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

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

pub(super) fn row_bytes(change: &TransactionRowChange) -> Result<usize, CassieError> {
    match change {
        TransactionRowChange::Upsert(payload) => {
            Ok(cassie_core::request::accounted::json::retained_write_payload_bytes(payload)?)
        }
        TransactionRowChange::Delete => Ok(0),
    }
}

impl<V> WriteMap<V> {
    pub(super) const fn entries(&self) -> &BTreeMap<String, V> {
        &self.entries
    }

    pub(super) fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries.get_mut(key)
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.values_mut()
    }

    #[cfg(test)]
    pub(super) fn from_untracked(entries: BTreeMap<String, V>) -> Self {
        Self {
            entries,
            memory: None,
        }
    }
}

impl<V: Clone> WriteMap<V> {
    /// Pre-admits every private directory and deep payload that the clone will own.
    pub(super) fn make_mut<'a>(
        owner: &'a mut Arc<Self>,
        controls: Option<&QueryExecutionControls>,
        value_bytes: impl Fn(&V) -> Result<usize, CassieError>,
    ) -> Result<&'a mut Self, CassieError> {
        if Arc::get_mut(owner).is_none() {
            let (memory, entries) = if owner.is_empty() {
                (None, BTreeMap::new())
            } else {
                let inline = size_of::<Self>() + 2 * size_of::<usize>();
                let directory = map_directory_bytes::<V>(owner.entries.len())?;
                let bytes = owner.entries.iter().try_fold(
                    inline.checked_add(directory).ok_or_else(overflow)?,
                    |total, (key, value)| {
                        let value = value_bytes(value)?;
                        total
                            .checked_add(key.len())
                            .and_then(|total| total.checked_add(value))
                            .ok_or_else(overflow)
                    },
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

    pub(super) fn insert(
        &mut self,
        key: String,
        value: V,
        controls: Option<&QueryExecutionControls>,
        value_bytes: impl Fn(&V) -> Result<usize, CassieError>,
    ) -> Result<(), CassieError> {
        let value_size = value_bytes(&value)?;
        let previous = self.entries.get_key_value(key.as_str());
        let released = previous.map_or(Ok(0), |(_, value)| value_bytes(value))?;
        let directory = if previous.is_none() {
            self.new_key_bytes(key.capacity())?
        } else {
            0
        };
        let split = if previous.is_none() {
            self.split_bytes()
        } else {
            0
        };
        self.reserve(
            directory
                .checked_add(value_size)
                .and_then(|bytes| bytes.checked_add(split))
                .ok_or_else(overflow)?,
            controls,
        )?;
        drop(self.entries.insert(key, value));
        self.release(released.saturating_add(split));
        Ok(())
    }

    pub(super) fn insert_clone(
        &mut self,
        key: &str,
        value: &V,
        controls: Option<&QueryExecutionControls>,
        value_bytes: impl Fn(&V) -> Result<usize, CassieError>,
    ) -> Result<(), CassieError> {
        self.insert_copied(
            key,
            value_bytes(value)?,
            || value.clone(),
            controls,
            value_bytes,
        )
    }

    fn insert_copied(
        &mut self,
        key: &str,
        value_size: usize,
        copy: impl FnOnce() -> V,
        controls: Option<&QueryExecutionControls>,
        value_bytes: impl Fn(&V) -> Result<usize, CassieError>,
    ) -> Result<(), CassieError> {
        let previous = self.entries.get_key_value(key);
        let replacing = previous.is_some();
        let released = previous.map_or(Ok(0), |(_, value)| value_bytes(value))?;
        let directory = if replacing {
            key.len()
        } else {
            self.new_key_bytes(key.len())?
        };
        let split = if replacing { 0 } else { self.split_bytes() };
        self.reserve(
            directory
                .checked_add(value_size)
                .and_then(|bytes| bytes.checked_add(split))
                .ok_or_else(overflow)?,
            controls,
        )?;
        drop(self.entries.insert(key.to_owned(), copy()));
        self.release(if replacing {
            released.saturating_add(directory)
        } else {
            released.saturating_add(split)
        });
        Ok(())
    }

    pub(super) fn remove(
        &mut self,
        key: &str,
        value_bytes: impl Fn(&V) -> Result<usize, CassieError>,
    ) -> Result<(), CassieError> {
        let Some((stored, value)) = self.entries.get_key_value(key) else {
            return Ok(());
        };
        let removed = stored
            .capacity()
            .checked_add(value_bytes(value)?)
            .ok_or_else(overflow)?;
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

    pub(super) fn reserve(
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
        let writes = WriteMap::make_mut(&mut transaction.writes, controls.as_ref(), |_| Ok(0))?;
        if let Some(rows) = writes.get_mut(collection) {
            WriteMap::make_mut(rows, controls.as_ref(), row_bytes)?.insert(
                id,
                change,
                controls.as_ref(),
                row_bytes,
            )?;
        } else {
            let mut rows = WriteMap::default();
            rows.insert(id, change, controls.as_ref(), row_bytes)?;
            writes.insert(
                collection.to_owned(),
                Arc::new(rows),
                controls.as_ref(),
                |_| Ok(0),
            )?;
        }
        Ok(())
    }

    pub(crate) fn stage_retry_document_write(
        &self,
        collection: &str,
        id: &str,
        payload: &serde_json::Value,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.ensure_transaction_writable()?;
        self.preflight_transaction_collections(&[collection.to_owned()])?;
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        let controls = Some(controls);
        let writes = WriteMap::make_mut(&mut transaction.writes, controls, |_| Ok(0))?;
        let bytes = cassie_core::request::accounted::json::retained_write_payload_bytes(payload)?;
        let copy = || TransactionRowChange::Upsert(payload.clone());
        if let Some(rows) = writes.get_mut(collection) {
            WriteMap::make_mut(rows, controls, row_bytes)?
                .insert_copied(id, bytes, copy, controls, row_bytes)?;
        } else {
            let mut rows = WriteMap::default();
            rows.insert_copied(id, bytes, copy, controls, row_bytes)?;
            writes.insert(collection.to_owned(), Arc::new(rows), controls, |_| Ok(0))?;
        }
        Ok(())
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

pub(super) fn remove_row(
    writes: &mut SharedTransactionWrites,
    collection: &str,
    id: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    if !writes
        .get(collection)
        .is_some_and(|rows| rows.contains_key(id))
    {
        return Ok(());
    }
    let writes = WriteMap::make_mut(writes, controls, |_| Ok(0))?;
    let rows = writes.get_mut(collection).expect("checked collection");
    if rows.len() == 1 {
        writes.remove(collection, |_| Ok(0))?;
    } else {
        WriteMap::make_mut(rows, controls, row_bytes)?.remove(id, row_bytes)?;
    }
    Ok(())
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
    let directory = WriteMap::make_mut(&mut filtered, controls, |_| Ok(0))?;
    for name in writes.keys().filter(|name| matches(name)) {
        directory.remove(name, |_| Ok(0))?;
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
    let writes = WriteMap::make_mut(writes, controls, |_| Ok(0))?;
    if let Some(existing) = writes.rename_key(current, next, controls)? {
        let merged = writes.get_mut(next).expect("renamed collection");
        let merged = WriteMap::make_mut(merged, controls, row_bytes)?;
        for (id, change) in existing.iter() {
            if !merged.contains_key(id) {
                merged.insert_clone(id, change, controls, row_bytes)?;
            }
        }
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
    let mut updated = writes.clone();
    let matching: Vec<_> = updated
        .keys()
        .filter(|name| crate::catalog::name_matches(name, collection))
        .cloned()
        .collect();
    if matching.is_empty() {
        return Ok(());
    }
    let root = WriteMap::make_mut(&mut updated, controls, |_| Ok(0))?;
    for name in matching {
        let rows = WriteMap::make_mut(
            root.get_mut(&name).expect("matched collection"),
            controls,
            row_bytes,
        )?;
        rows.reserve(
            rows.len().checked_mul(next.len()).ok_or_else(overflow)?,
            controls,
        )?;
        for change in rows.values_mut() {
            if let TransactionRowChange::Upsert(payload) = change {
                super::rename_payload_field(payload, current, next);
            }
        }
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
    use crate::runtime::accounted::json::{retained_bytes, JSON_MAP_ENTRY_BYTES};
    let payload_bytes = retained_bytes(payload)?;
    let default_bytes = retained_bytes(default_value)?;
    let bytes = payload_bytes
        .checked_add(default_bytes)
        .and_then(|bytes| bytes.checked_add(JSON_MAP_ENTRY_BYTES))
        .and_then(|bytes| bytes.checked_add(field.len()))
        .ok_or_else(overflow)?;
    controls.reserve_query_memory(bytes)
}

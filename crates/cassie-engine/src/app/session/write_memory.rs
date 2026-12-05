//! Retained transaction write directories and their copy-on-write ownership.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::ops::Deref;
use std::sync::Arc;

use super::{CassieError, CassieSession, SharedTransactionWrites, TransactionRowChange};
use crate::midge::adapter::PublicationControlScope;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};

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

/// Charges one whole internal BTree node per key, including spare capacity.
fn entry_bytes<V>(key_bytes: usize) -> Result<usize, CassieError> {
    map_entry_bytes::<V>()
        .checked_add(key_bytes)
        .ok_or_else(overflow)
}

const fn map_entry_bytes<V>() -> usize {
    11 * (size_of::<String>() + size_of::<V>()) + 16 * size_of::<usize>()
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("transaction write memory accounting overflow".to_owned())
}

pub(super) fn row_bytes(change: &TransactionRowChange) -> Result<usize, CassieError> {
    match change {
        TransactionRowChange::Upsert(payload) => {
            crate::runtime::accounted::json::retained_bytes(payload)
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
                let bytes = owner.entries.iter().try_fold(
                    size_of::<Self>() + 2 * size_of::<usize>(),
                    |total, (key, value)| {
                        let entry = entry_bytes::<V>(key.len())?
                            .checked_add(value_bytes(value)?)
                            .ok_or_else(overflow)?;
                        total.checked_add(entry).ok_or_else(overflow)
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
            entry_bytes::<V>(key.capacity())?
        } else {
            0
        };
        self.reserve(
            directory.checked_add(value_size).ok_or_else(overflow)?,
            controls,
        )?;
        drop(self.entries.insert(key, value));
        self.release(released);
        Ok(())
    }

    pub(super) fn insert_clone(
        &mut self,
        key: &str,
        value: &V,
        controls: Option<&QueryExecutionControls>,
        value_bytes: impl Fn(&V) -> Result<usize, CassieError>,
    ) -> Result<(), CassieError> {
        let value_size = value_bytes(value)?;
        let previous = self.entries.get_key_value(key);
        let replacing = previous.is_some();
        let released = previous.map_or(Ok(0), |(_, value)| value_bytes(value))?;
        let directory = if previous.is_none() {
            entry_bytes::<V>(key.len())?
        } else {
            key.len()
        };
        self.reserve(
            directory.checked_add(value_size).ok_or_else(overflow)?,
            controls,
        )?;
        drop(self.entries.insert(key.to_owned(), value.clone()));
        self.release(if replacing {
            released.saturating_add(directory)
        } else {
            released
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
        let released = if self.entries.len() > 1 {
            removed
                .checked_add(map_entry_bytes::<V>())
                .ok_or_else(overflow)?
        } else {
            removed
        };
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
        self.reserve(entry_bytes::<V>(next.len())?, controls)?;
        let (_, value) = self.entries.remove_entry(current).expect("known key");
        let replaced = self.entries.insert(next.to_owned(), value);
        let released = if existing_target {
            previous_capacity.saturating_add(entry_bytes::<V>(next.len())?)
        } else {
            previous_capacity
        };
        self.release(released);
        Ok(replaced)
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

pub(super) fn shared_collection_bytes<T>(_: &T) -> Result<usize, CassieError> {
    Ok(0)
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
        let writes = WriteMap::make_mut(
            &mut transaction.writes,
            controls.as_ref(),
            shared_collection_bytes,
        )?;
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
                shared_collection_bytes,
            )?;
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
    let writes = WriteMap::make_mut(writes, controls, shared_collection_bytes)?;
    let rows = writes.get_mut(collection).expect("checked collection");
    if rows.len() == 1 {
        writes.remove(collection, shared_collection_bytes)?;
    } else {
        WriteMap::make_mut(rows, controls, row_bytes)?.remove(id, row_bytes)?;
    }
    Ok(())
}

pub(super) fn discard_collection(
    writes: &mut SharedTransactionWrites,
    collection: &str,
) -> Result<(), CassieError> {
    let matching: Vec<_> = writes
        .keys()
        .filter(|name| crate::catalog::name_matches(name, collection))
        .cloned()
        .collect();
    if !matching.is_empty() {
        let controls = controls();
        let writes = WriteMap::make_mut(writes, controls.as_ref(), shared_collection_bytes)?;
        for name in matching {
            writes.remove(&name, shared_collection_bytes)?;
        }
    }
    Ok(())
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
    let writes = WriteMap::make_mut(writes, controls, shared_collection_bytes)?;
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
    let root = WriteMap::make_mut(&mut updated, controls, shared_collection_bytes)?;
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

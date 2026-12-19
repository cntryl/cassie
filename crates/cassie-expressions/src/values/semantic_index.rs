//! Immutable fingerprint indexes whose values retain leased semantic records.
use foldhash::fast::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};
use std::mem::size_of;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};
use cassie_runtime::CassieError;

mod entry;
mod ordered;
pub use entry::Entry;
use entry::{OccupiedEntry, VacantEntry};
pub use ordered::OrderedEntries;

/// Passes a key's fingerprint through as its bucket hash. The fingerprint is
/// already the randomly seeded `hasher` output, so hashing it again would only
/// repeat the work. That hasher is the seeded `foldhash` hasher: `SipHash` cost
/// a visible share of grouping and join lookups.
#[derive(Default)]
struct Fingerprint(u64);

impl Hasher for Fingerprint {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*byte);
        }
    }

    fn write_u64(&mut self, fingerprint: u64) {
        self.0 = fingerprint;
    }
}

/// Fingerprint to the newest record in that fingerprint's collision chain.
type Heads = HashMap<u64, usize, BuildHasherDefault<Fingerprint>>;

/// Marks the end of a collision chain.
const END: usize = usize::MAX;

/// One record in the shared arena, linked to the next record whose key has
/// the same fingerprint.
#[derive(Debug)]
struct Slot<K, V> {
    record: (K, V),
    next: usize,
}

/// A fingerprint index over one record arena.
///
/// Records live contiguously in insertion order. Each fingerprint names the
/// head of a chain through the arena, so a new key costs one arena push and,
/// for a new fingerprint, one table entry: no per-key directory allocation or
/// reservation.
#[derive(Debug)]
pub struct KeyedMap<K, V> {
    heads: Heads,
    slots: Vec<Slot<K, V>>,
    /// Covers the fingerprint table.
    memory: Option<QueryMemoryReservation>,
    /// Covers the arena's capacity.
    slot_memory: Option<QueryMemoryReservation>,
    prepaid: Option<(usize, QueryMemoryReservation)>,
    hasher: RandomState,
}

impl<K, V> Default for KeyedMap<K, V> {
    fn default() -> Self {
        Self {
            heads: Heads::default(),
            slots: Vec::new(),
            memory: None,
            slot_memory: None,
            prepaid: None,
            hasher: RandomState::default(),
        }
    }
}

impl<K: Eq + Hash, V> KeyedMap<K, V> {
    /// Creates an empty retained keyed map.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn new(controls: Option<&QueryExecutionControls>) -> Result<Self, CassieError> {
        let memory = controls
            .map(|controls| controls.reserve_query_memory(0))
            .transpose()?;
        let slot_memory = memory
            .as_ref()
            .map(|memory| memory.try_sibling(0))
            .transpose()?;
        Ok(Self {
            memory,
            slot_memory,
            ..Self::default()
        })
    }

    /// Admits the entire bounded build before callers construct their first key.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn with_prepaid_capacity(
        controls: &QueryExecutionControls,
        capacity: usize,
    ) -> Result<Self, CassieError> {
        let mut result = Self {
            prepaid: Some((
                capacity,
                controls.reserve_query_memory(Self::build_storage_bytes(capacity)?)?,
            )),
            ..Self::default()
        };
        result.try_reserve(capacity)?;
        grow(&mut result.slots, capacity, None)?;
        Ok(result)
    }

    /// Full fingerprint table plus the record arena.
    ///
    /// # Errors
    /// Returns a resource accounting overflow.
    pub fn build_storage_bytes(capacity: usize) -> Result<usize, CassieError> {
        add(
            hash_table_bytes::<(u64, usize)>(capacity)?,
            mul(capacity, size_of::<Slot<K, V>>())?,
        )
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.heads.capacity()
    }

    /// Reserves fingerprint table room for `additional` more fingerprints.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), CassieError> {
        let needed = add(self.heads.len(), additional)?;
        if self
            .prepaid
            .as_ref()
            .is_some_and(|(limit, _)| needed > *limit)
        {
            return Err(CassieError::ResourceLimit(
                "semantic build capacity exhausted".into(),
            ));
        }
        if needed <= self.heads.capacity() {
            return Ok(());
        }
        let bound = hash_table_bytes::<(u64, usize)>(needed)?;
        let replacement_memory = self
            .memory
            .as_ref()
            .map(|memory| memory.try_sibling(bound))
            .transpose()?;
        let mut replacement = Heads::default();
        replacement
            .try_reserve(needed)
            .map_err(|error| allocation(&error))?;
        if hash_table_bytes::<(u64, usize)>(replacement.capacity())? > bound {
            return Err(CassieError::ResourceLimit(
                "semantic index allocator exceeded admission".into(),
            ));
        }
        replacement.extend(self.heads.drain());
        let old = std::mem::replace(&mut self.heads, replacement);
        drop(old);
        self.memory = replacement_memory;
        Ok(())
    }

    /// The arena position of `key`, whose fingerprint is `hash`.
    fn find(&self, hash: u64, key: &K) -> Option<usize> {
        let mut position = *self.heads.get(&hash)?;
        while position != END {
            let slot = &self.slots[position];
            if &slot.record.0 == key {
                return Some(position);
            }
            position = slot.next;
        }
        None
    }

    /// The stable arena position of `key`: records are never moved, so a
    /// position names the same record until it is removed.
    pub fn position(&self, key: &K) -> Option<usize> {
        self.find(self.hasher.hash_one(key), key)
    }

    /// The record at an arena `position` from [`Self::position`] or, for a
    /// map only inserted into, from its length before an insertion.
    pub fn record_mut(&mut self, position: usize) -> Option<&mut V> {
        self.slots.get_mut(position).map(|slot| &mut slot.record.1)
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        let position = self.find(self.hasher.hash_one(key), key)?;
        Some(&self.slots[position].record.1)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let position = self.find(self.hasher.hash_one(key), key)?;
        Some(&mut self.slots[position].record.1)
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(key, _)| key)
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let hash = self.hasher.hash_one(key);
        let position = self.find(hash, key)?;
        self.unlink(hash, position, self.slots[position].next);
        let last = self.slots.len() - 1;
        if position != last {
            // The last record moves into `position`: repoint its link.
            let moved = self.hasher.hash_one(&self.slots[last].record.0);
            self.relink(moved, last, position);
        }
        Some(self.slots.swap_remove(position).record.1)
    }

    /// Replaces the link to `position` in `hash`'s chain with `next`.
    fn unlink(&mut self, hash: u64, position: usize, next: usize) {
        let head = self.heads.get_mut(&hash).expect("linked fingerprint");
        if *head == position {
            if next == END {
                self.heads.remove(&hash);
            } else {
                *head = next;
            }
            return;
        }
        let mut current = *head;
        while self.slots[current].next != position {
            current = self.slots[current].next;
        }
        self.slots[current].next = next;
    }

    /// Repoints the link to `from` in `hash`'s chain at `to`.
    fn relink(&mut self, hash: u64, from: usize, to: usize) {
        let head = self.heads.get_mut(&hash).expect("linked fingerprint");
        if *head == from {
            *head = to;
            return;
        }
        let mut current = *head;
        while self.slots[current].next != from {
            current = self.slots[current].next;
        }
        self.slots[current].next = to;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn index_storage_bytes(&self) -> usize {
        self.memory
            .as_ref()
            .map_or(0, QueryMemoryReservation::bytes)
            + self
                .slot_memory
                .as_ref()
                .map_or(0, QueryMemoryReservation::bytes)
    }

    /// Finds or creates a keyed entry.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn entry(&mut self, key: K) -> Result<Entry<'_, K, V>, CassieError> {
        let hash = self.hasher.hash_one(&key);
        if let Some(position) = self.find(hash, &key) {
            return Ok(Entry::Occupied(OccupiedEntry {
                value: &mut self.slots[position].record,
            }));
        }
        if self
            .prepaid
            .as_ref()
            .is_some_and(|(limit, _)| self.slots.len() >= *limit)
        {
            return Err(CassieError::ResourceLimit(
                "semantic build capacity exhausted".into(),
            ));
        }
        if !self.heads.contains_key(&hash) {
            self.try_reserve(1)?;
        }
        grow(&mut self.slots, 1, self.slot_memory.as_mut())?;
        Ok(Entry::Vacant(VacantEntry {
            slots: &mut self.slots,
            head: self.heads.entry(hash).or_insert(END),
            key,
        }))
    }

    /// Inserts a key and value, returning the previous value if present.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn insert(&mut self, key: K, value: V) -> Result<Option<V>, CassieError> {
        match self.entry(key)? {
            Entry::Occupied(mut entry) => Ok(Some(std::mem::replace(entry.get_mut(), value))),
            Entry::Vacant(entry) => {
                entry.insert(value);
                Ok(None)
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.slots
            .iter()
            .map(|slot| (&slot.record.0, &slot.record.1))
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.slots.iter_mut().map(|slot| &mut slot.record.1)
    }

    /// Drains entries in stable key order.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn into_sorted_entries(self) -> Result<OrderedEntries<K, V>, CassieError>
    where
        K: Ord,
    {
        let length = self.slots.len();
        let memory = self
            .memory
            .as_ref()
            .or_else(|| self.prepaid.as_ref().map(|(_, memory)| memory))
            .map(|memory| memory.try_sibling(mul(length, size_of::<(K, V)>())?))
            .transpose()?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(length)
            .map_err(|error| allocation(&error))?;
        if values.capacity() > length && size_of::<(K, V)>() != 0 {
            return Err(CassieError::ResourceLimit(
                "semantic drain allocator exceeded admission".into(),
            ));
        }
        values.extend(self.slots.into_iter().map(|slot| slot.record));
        // The in-place unstable sort uses no heap scratch and preserves key ordering.
        values.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Ok(OrderedEntries { values, memory })
    }
}

#[derive(Debug, Default)]
pub struct KeyedSet<K> {
    map: KeyedMap<K, ()>,
}
impl<K: Eq + Hash> KeyedSet<K> {
    /// Creates an empty retained keyed set.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn new(controls: Option<&QueryExecutionControls>) -> Result<Self, CassieError> {
        Ok(Self {
            map: KeyedMap::new(controls)?,
        })
    }
    /// Inserts a key, reporting whether it was newly added.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn insert(&mut self, key: K) -> Result<bool, CassieError> {
        self.map.insert(key, ()).map(|old| old.is_none())
    }
    pub fn contains(&self, key: &K) -> bool {
        self.map.get(key).is_some()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.map.capacity()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[must_use]
    pub fn index_storage_bytes(&self) -> usize {
        self.map.index_storage_bytes()
    }
    pub fn iter(&self) -> impl Iterator<Item = &K> {
        self.map.iter().map(|(key, ())| key)
    }
    /// Builds a retained keyed set from an iterator.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn try_from_iter(
        values: impl IntoIterator<Item = K>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        let mut result = Self::new(controls)?;
        for value in values {
            result.insert(value)?;
        }
        Ok(result)
    }
}

fn grow<T>(
    values: &mut Vec<T>,
    additional: usize,
    memory: Option<&mut QueryMemoryReservation>,
) -> Result<(), CassieError> {
    if let Some(memory) = memory {
        let needed = add(values.len(), additional)?;
        if needed <= values.capacity() {
            return Ok(());
        }
        let capacity = needed
            .checked_next_power_of_two()
            .ok_or_else(|| CassieError::ResourceLimit("semantic directory overflow".into()))?;
        let old_bytes = mul(values.capacity(), size_of::<T>())?;
        let (mut replacement, replacement_memory) =
            cassie_runtime::memory::owned::try_reserve_vec(capacity, memory)?;
        replacement.append(values);
        let old = std::mem::replace(values, replacement);
        drop(old);
        memory.shrink_to(memory.bytes() - old_bytes);
        memory.absorb(replacement_memory);
        return Ok(());
    }
    let needed = add(values.len(), additional)?;
    if needed > values.capacity() {
        // Double an arena that grows one record at a time; a first reservation
        // (a prepaid build) takes exactly what it asks for.
        let capacity = if values.capacity() == 0 {
            needed
        } else {
            needed
                .checked_next_power_of_two()
                .ok_or_else(|| CassieError::ResourceLimit("semantic directory overflow".into()))?
        };
        let mut replacement = Vec::new();
        replacement
            .try_reserve_exact(capacity)
            .map_err(|error| allocation(&error))?;
        if replacement.capacity() > capacity && size_of::<T>() != 0 {
            return Err(CassieError::ResourceLimit(
                "semantic directory exceeded admission".into(),
            ));
        }
        replacement.append(values);
        *values = replacement;
    }
    Ok(())
}
fn allocation(error: &std::collections::TryReserveError) -> CassieError {
    cassie_runtime::memory::owned::allocation_error(error)
}

#[cfg(test)]
mod tests;

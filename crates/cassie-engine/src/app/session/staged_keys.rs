//! Finds a transaction's staged rows by the key they have in an index.
//!
//! Comparing every new row with every staged row makes a transaction quadratic
//! in its rows. So the staged rows are also kept in the order of a key,
//! starting with the first lookup by that key. Later versions of the rows share
//! that order and keep it up to date. Index scans merge the same order into
//! the stored entries.

use std::mem::size_of;
use std::sync::Arc;

use cassie_runtime::CassieError;
use cassie_runtime::controls::QueryMemoryReservation;

use super::TransactionRowChange;
use super::collection_changes::{StagedRow, sum};
use super::shared_list::SharedList;
use crate::app::unique_rules::{KeyDefinition, UniqueKey};

/// With this few rows, comparing each one costs less than ordering them.
const COMPARED_ROWS: usize = 16;

/// The orders that one version of the rows has. Their memory belongs to the
/// request that the rows themselves are charged to.
#[derive(Debug, Default)]
pub(super) struct StagedKeys {
    directories: Vec<KeyDirectory>,
    memory: Option<QueryMemoryReservation>,
}

/// The staged rows that have a key under one definition, in key order.
#[derive(Debug, Clone)]
struct KeyDirectory {
    definition: Arc<KeyDefinition>,
    rows: SharedList<KeyedRow>,
    /// The keys without the list that orders them.
    key_bytes: usize,
}

/// A staged row and its index entry's key, which ends with the row's id.
#[derive(Debug, Clone)]
pub(super) struct KeyedRow {
    pub(super) key: Arc<[u8]>,
    pub(super) row: Arc<StagedRow>,
}

/// What one changed row means for each order. An order whose key cannot be
/// derived from the row has none.
pub(super) struct KeyChanges(Vec<Option<KeyChange>>);

struct KeyChange {
    removed: Option<KeyedRow>,
    added: Option<KeyedRow>,
}

impl StagedKeys {
    /// The first row, in id order, that holds `key` and is not `except`.
    pub(super) fn find(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        row_memory: Option<&QueryMemoryReservation>,
        definition: &Arc<KeyDefinition>,
        key: &UniqueKey,
        except: Option<&str>,
    ) -> Result<Option<String>, CassieError> {
        if rows.len() <= COMPARED_ROWS {
            for row in rows.iter() {
                if except == Some(row.id.as_str()) {
                    continue;
                }
                let _derivation_memory =
                    KeyedRow::reserve_derivation(row_memory, Some(row), None, 1)?;
                if definition.key_of_change(&row.change)?.as_ref() == Some(key) {
                    return Ok(Some(row.id.clone()));
                }
            }
            return Ok(None);
        }
        let prefix = key.index_entry_prefix();
        let ordered = &self.directory(rows, row_memory, definition)?.rows;
        let start = ordered.lower_bound(|entry| entry.key.as_ref().cmp(&prefix));
        Ok(ordered
            .between(start, ordered.end())
            .take_while(|entry| entry.key.starts_with(&prefix))
            .find(|entry| except != Some(entry.row.id.as_str()))
            .map(|entry| entry.row.id.clone()))
    }

    /// Every row that has a key under `definition`, in key order.
    pub(super) fn in_key_order(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        row_memory: Option<&QueryMemoryReservation>,
        definition: &Arc<KeyDefinition>,
    ) -> Result<SharedList<KeyedRow>, CassieError> {
        Ok(self.directory(rows, row_memory, definition)?.rows.clone())
    }

    fn directory(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        row_memory: Option<&QueryMemoryReservation>,
        definition: &Arc<KeyDefinition>,
    ) -> Result<&KeyDirectory, CassieError> {
        let known = self
            .directories
            .iter()
            .position(|directory| directory.definition.is(definition));
        if let Some(at) = known {
            // Statements resolve equal definitions of their own. Keeping the
            // current one makes this comparison cheap for its other rows.
            self.directories[at].definition = Arc::clone(definition);
            return Ok(&self.directories[at]);
        }
        // A changed table leaves the order of its former key behind.
        self.directories
            .retain(|directory| directory.definition.shares_row_schema(definition));
        self.reserve(size_of::<KeyDirectory>(), row_memory)?;
        self.directories.push(KeyDirectory {
            definition: Arc::clone(definition),
            rows: SharedList::default(),
            key_bytes: 0,
        });
        if let Err(error) = self.order_rows(rows, row_memory, definition) {
            self.directories.pop();
            self.release();
            return Err(error);
        }
        Ok(self.directories.last().expect("built directory"))
    }

    /// Fills the newest order. Each row gives back what it did not need before
    /// the next one is admitted, since few of them split a chunk.
    fn order_rows(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        row_memory: Option<&QueryMemoryReservation>,
        definition: &Arc<KeyDefinition>,
    ) -> Result<(), CassieError> {
        for row in rows.iter() {
            let _derivation_memory = KeyedRow::reserve_derivation(row_memory, Some(row), None, 1)?;
            if let Some(added) = KeyedRow::new(definition, row)? {
                self.reserve(added.reserved_bytes(), row_memory)?;
                self.directories
                    .last_mut()
                    .expect("order being built")
                    .add(added);
                self.release();
            }
        }
        Ok(())
    }

    /// Derives the keys of a row that is about to change and admits the memory
    /// that following the change takes.
    pub(super) fn prepare(
        &mut self,
        removed: Option<&Arc<StagedRow>>,
        added: Option<&Arc<StagedRow>>,
        row_memory: Option<&QueryMemoryReservation>,
    ) -> Result<KeyChanges, CassieError> {
        if self.directories.is_empty() {
            return Ok(KeyChanges(Vec::new()));
        }
        let _derivation_memory =
            KeyedRow::reserve_derivation(row_memory, removed, added, self.directories.len())?;
        let keyed = |definition: &KeyDefinition, row: Option<&Arc<StagedRow>>| {
            row.map_or(Ok(None), |row| KeyedRow::new(definition, row))
        };
        let changes = self
            .directories
            .iter()
            .map(|directory| {
                Some(KeyChange {
                    removed: keyed(&directory.definition, removed).ok()?,
                    added: keyed(&directory.definition, added).ok()?,
                })
            })
            .collect::<Vec<_>>();
        let added = changes
            .iter()
            .flatten()
            .filter_map(|key| key.added.as_ref());
        let bytes = added.map(KeyedRow::reserved_bytes).sum();
        if bytes > 0 {
            self.reserve(bytes, row_memory)?;
        }
        Ok(KeyChanges(changes))
    }

    /// Follows the change that `changes` was prepared for.
    pub(super) fn apply(&mut self, changes: KeyChanges) {
        if self.directories.is_empty() {
            return;
        }
        let mut changes = changes.0.into_iter();
        self.directories.retain_mut(|directory| {
            // Without its order, the next lookup by a key derives it from every
            // row again and reports the failure where the row is checked.
            let Some(Some(change)) = changes.next() else {
                return false;
            };
            if let Some(removed) = change.removed {
                directory.remove(&removed);
            }
            if let Some(added) = change.added {
                directory.add(added);
            }
            true
        });
        self.release();
    }

    pub(super) fn fork(
        &self,
        row_memory: Option<&QueryMemoryReservation>,
    ) -> Result<Self, CassieError> {
        let mut fork = Self::default();
        if !self.directories.is_empty() {
            fork.reserve(self.retained_bytes(), row_memory)?;
            fork.directories.clone_from(&self.directories);
        }
        Ok(fork)
    }

    fn retained_bytes(&self) -> usize {
        self.directories
            .iter()
            .map(|directory| {
                size_of::<KeyDirectory>() + directory.rows.directory_bytes() + directory.key_bytes
            })
            .sum()
    }

    fn reserve(
        &mut self,
        bytes: usize,
        row_memory: Option<&QueryMemoryReservation>,
    ) -> Result<(), CassieError> {
        if let Some(memory) = self.memory.as_mut() {
            memory.try_grow(bytes)
        } else {
            let bytes = sum(&[self.retained_bytes(), bytes])?;
            self.memory = row_memory
                .map(|memory| memory.try_sibling(bytes))
                .transpose()?;
            Ok(())
        }
    }

    fn release(&mut self) {
        let retained = self.retained_bytes();
        if let Some(memory) = self.memory.as_mut() {
            memory.shrink_to(retained.min(memory.bytes()));
        }
    }
}

impl KeyDirectory {
    fn add(&mut self, added: KeyedRow) {
        self.key_bytes += added.key_bytes();
        match self.rows.search(|entry| entry.key.cmp(&added.key)) {
            Ok(at) => self.key_bytes -= self.rows.replace(at, added).key_bytes(),
            Err(at) => self.rows.insert(at, added),
        }
    }

    fn remove(&mut self, removed: &KeyedRow) {
        if let Ok(at) = self.rows.search(|entry| entry.key.cmp(&removed.key)) {
            self.key_bytes -= self.rows.remove(at).key_bytes();
        }
    }
}

impl KeyedRow {
    /// `None` when `definition` gives the row no key.
    fn new(definition: &KeyDefinition, row: &Arc<StagedRow>) -> Result<Option<Self>, CassieError> {
        Ok(definition.key_of_change(&row.change)?.map(|key| Self {
            key: key.into_index_entry(&row.id).into(),
            row: Arc::clone(row),
        }))
    }

    /// The key with its shared header.
    fn key_bytes(&self) -> usize {
        2 * size_of::<usize>() + self.key.len()
    }

    /// The most that ordering this row can add: its key, and a split chunk.
    fn reserved_bytes(&self) -> usize {
        self.key_bytes() + SharedList::<Self>::CHUNK_BYTES
    }

    /// Bounds a decoded row and the temporary values and encoded key created from it.
    fn derivation_bytes(row: Option<&Arc<StagedRow>>) -> Result<usize, CassieError> {
        let Some(row) = row else {
            return Ok(0);
        };
        let TransactionRowChange::Upsert(payload) = &row.change else {
            return Ok(0);
        };
        let payload_bytes = payload.unpacked_bytes();
        sum(&[
            payload.unpacking_bytes(),
            payload_bytes,
            payload_bytes,
            row.id.capacity(),
        ])
    }

    fn reserve_derivation(
        row_memory: Option<&QueryMemoryReservation>,
        first: Option<&Arc<StagedRow>>,
        second: Option<&Arc<StagedRow>>,
        repeats: usize,
    ) -> Result<Option<QueryMemoryReservation>, CassieError> {
        let per_key = sum(&[
            Self::derivation_bytes(first)?,
            Self::derivation_bytes(second)?,
        ])?;
        let mut bytes = 0;
        for _ in 0..repeats {
            bytes = sum(&[bytes, per_key])?;
        }
        row_memory
            .map(|memory| memory.try_sibling(bytes))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use cassie_runtime::controls::QueryExecutionControls;
    use serde_json::{Map, Value, json};

    use super::*;
    use crate::app::{CollectionChanges, TransactionRowChange};
    use crate::config::CassieRuntimeLimits;
    use crate::types::DataType;

    /// Refs #2766.
    #[test]
    fn should_reserve_payload_decode_before_deriving_staged_keys() {
        // Arrange
        const BUDGET: usize = 8 * 1024 * 1024;
        const REMAINING: usize = 256 * 1024;

        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: BUDGET,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let definition = KeyDefinition::of_column("id", DataType::Int);
        let mut changes = CollectionChanges::default();
        for id in 0..17 {
            changes
                .insert(
                    format!("row-{id}"),
                    TransactionRowChange::upsert(&json!({"id": id})).expect("pack small row"),
                    Some(&controls),
                )
                .expect("stage small row");
        }
        let _ordered = changes
            .in_key_order(&definition)
            .expect("establish unique-key directory");
        let used = controls.current_query_memory_bytes();
        let filler_bytes = BUDGET
            .checked_sub(used)
            .and_then(|available| available.checked_sub(REMAINING))
            .expect("setup fits with the decode headroom");
        let _filler = controls
            .reserve_query_memory(filler_bytes)
            .expect("leave room for row staging but not payload decode");

        let mut fields = Map::new();
        fields.insert("id".to_owned(), json!(99));
        for field in 0..10_000 {
            fields.insert(format!("field-{field}"), json!(field));
        }
        let payload = Value::Object(fields);
        let change = TransactionRowChange::upsert(&payload).expect("pack large row");
        let TransactionRowChange::Upsert(document) = &change else {
            panic!("upsert payload");
        };
        assert!(document.unpacking_bytes() > REMAINING);
        assert!(document.heap_bytes() < REMAINING * 3 / 4);

        // Act
        let result = changes.insert("row-large".to_owned(), change, Some(&controls));

        // Assert
        let error = result.expect_err("key derivation decode must be admitted first");
        assert!(
            error.to_string().contains("query memory budget exceeded"),
            "{error}"
        );
    }
}

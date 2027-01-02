//! Finds a transaction's staged rows by the key they have in an index.
//!
//! Comparing every new row with every staged row makes a transaction quadratic
//! in its rows. So the staged rows are also kept in the order of a key,
//! starting with the first lookup by that key. Later versions of the rows share
//! that order and keep it up to date. Index scans merge the same order into
//! the stored entries.

use std::mem::size_of;
use std::sync::Arc;

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use super::collection_changes::{sum, StagedRow};
use super::shared_list::SharedList;
use crate::app::unique_rules::{KeyDefinition, UniqueKey};
use crate::executor::filter::EvaluationMemory;
use crate::midge::adapter::PublicationControlScope;
use cassie_runtime::memory::retained::mul;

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
            let controls = PublicationControlScope::current_query_controls();
            let controls = controls.as_ref();
            for row in rows.iter() {
                if except == Some(row.id.as_str()) {
                    continue;
                }
                let memory = derivation_memory(row_memory, controls)?;
                if definition
                    .key_of_change_with_memory(&row.change, controls, memory.as_ref())?
                    .as_ref()
                    == Some(key)
                {
                    return Ok(Some(row.id.clone()));
                }
            }
            return Ok(None);
        }
        let controls = PublicationControlScope::current_query_controls();
        let controls = controls.as_ref();
        let memory = derivation_memory(row_memory, controls)?;
        let prefix = key.index_entry_prefix(memory.as_ref())?;
        let ordered = &self.directory(rows, row_memory, controls, definition)?.rows;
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
        Ok(self
            .directory(
                rows,
                row_memory,
                PublicationControlScope::current_query_controls().as_ref(),
                definition,
            )?
            .rows
            .clone())
    }

    fn directory(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        row_memory: Option<&QueryMemoryReservation>,
        controls: Option<&QueryExecutionControls>,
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
        self.reserve(size_of::<KeyDirectory>(), row_memory, controls)?;
        self.directories.push(KeyDirectory {
            definition: Arc::clone(definition),
            rows: SharedList::default(),
            key_bytes: 0,
        });
        if let Err(error) = self.order_rows(rows, row_memory, controls, definition) {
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
        controls: Option<&QueryExecutionControls>,
        definition: &Arc<KeyDefinition>,
    ) -> Result<(), CassieError> {
        for row in rows.iter() {
            let memory = derivation_memory(row_memory, controls)?;
            if let Some(added) = KeyedRow::new(definition, row, controls, memory.as_ref())? {
                self.reserve(added.reserved_bytes(), row_memory, controls)?;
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
        let controls = PublicationControlScope::current_query_controls();
        let controls = controls.as_ref();
        let memory = derivation_memory(row_memory, controls)?;
        let keyed = |definition: &KeyDefinition, row: Option<&Arc<StagedRow>>| {
            row.map_or(Ok(None), |row| {
                KeyedRow::new(definition, row, controls, memory.as_ref())
            })
        };
        let changes = self
            .directories
            .iter()
            .map(|directory| {
                let change = keyed(&directory.definition, removed).and_then(|removed| {
                    let added = keyed(&directory.definition, added)?;
                    Ok(KeyChange { removed, added })
                });
                match change {
                    Ok(change) => Ok(Some(change)),
                    Err(error) if stops_statement(&error) => Err(error),
                    Err(_) => Ok(None),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let added = changes
            .iter()
            .flatten()
            .filter_map(|key| key.added.as_ref());
        let bytes = added.map(KeyedRow::reserved_bytes).sum();
        if bytes > 0 {
            self.reserve(bytes, row_memory, controls)?;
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
            fork.reserve(
                self.retained_bytes(),
                row_memory,
                PublicationControlScope::current_query_controls().as_ref(),
            )?;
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
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        if let Some(memory) = self.memory.as_mut() {
            memory.try_grow(bytes)
        } else {
            let bytes = sum(&[self.retained_bytes(), bytes])?;
            self.memory = match (row_memory, controls) {
                (Some(memory), _) => Some(memory.try_sibling(bytes)?),
                (None, Some(controls)) => Some(controls.reserve_query_memory(bytes)?),
                (None, None) => None,
            };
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
    fn new(
        definition: &KeyDefinition,
        row: &Arc<StagedRow>,
        controls: Option<&QueryExecutionControls>,
        memory: Option<&EvaluationMemory>,
    ) -> Result<Option<Self>, CassieError> {
        let held = memory.map_or(0, EvaluationMemory::bytes);
        let key = definition.key_of_change_with_memory(&row.change, controls, memory)?;
        let entry = key
            .map(|key| {
                if let Some(memory) = memory {
                    // The entry grows by the id, in which a zero byte takes two,
                    // and is then copied into its final allocation.
                    let id_bytes = mul(row.id.len(), 2)?;
                    let entry_bytes = sum(&[key.encoded_bytes(), id_bytes, 16])?;
                    memory.grow(mul(entry_bytes, 3)?)?;
                }
                Ok::<Arc<[u8]>, CassieError>(key.into_index_entry(&row.id).into())
            })
            .transpose()?;
        if let Some(memory) = memory {
            // Only the entry outlives the derivation.
            let kept = entry.as_ref().map_or(0, |entry| entry.len());
            memory.shrink_to(memory.bytes().min(sum(&[held, kept])?));
        }
        Ok(entry.map(|key| Self {
            key,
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
}

/// Whether `error` is about the statement and not about a value of the row.
fn stops_statement(error: &CassieError) -> bool {
    matches!(
        error,
        CassieError::ResourceLimit(_)
            | CassieError::QueryCanceled
            | CassieError::DeadlineExceeded
            | CassieError::CopyWritePressureDeadlineExceeded
    )
}

/// Memory for deriving keys, which grows before each step that allocates.
fn derivation_memory(
    row_memory: Option<&QueryMemoryReservation>,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<EvaluationMemory>, CassieError> {
    let reservation = match (row_memory, controls) {
        (Some(memory), _) => Some(memory.try_sibling(0)?),
        (None, Some(controls)) => Some(controls.reserve_query_memory(0)?),
        (None, None) => None,
    };
    Ok(reservation.map(EvaluationMemory::from_reservation))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::{json, Map, Value};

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

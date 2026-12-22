//! Finds a transaction's staged rows by unique key.
//!
//! Comparing every new row with every staged row makes a transaction quadratic
//! in its rows. So the staged rows are also ordered by the hash of a rule's
//! key, starting with the first lookup by that rule. Later versions of the rows
//! share that order and keep it up to date.

use std::cmp::Ordering;
use std::hash::{BuildHasher, RandomState};
use std::mem::size_of;
use std::sync::Arc;

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use super::collection_changes::{sum, StagedRow};
use super::shared_list::SharedList;
use super::write_memory;
use crate::app::unique_rules::{KeyDefinition, UniqueKey};

/// With this few rows, comparing each one costs less than ordering them.
const COMPARED_ROWS: usize = 16;

#[derive(Debug, Default)]
pub(super) struct StagedKeys {
    directories: Vec<KeyDirectory>,
    memory: Option<QueryMemoryReservation>,
}

/// The staged rows that hold a key under one rule, in (key hash, id) order.
#[derive(Debug, Clone)]
struct KeyDirectory {
    definition: Arc<KeyDefinition>,
    hasher: RandomState,
    rows: SharedList<KeyedRow>,
}

#[derive(Debug, Clone)]
struct KeyedRow {
    hash: u64,
    row: Arc<StagedRow>,
}

impl StagedKeys {
    /// The first row, in id order, that holds `key` and is not `except`.
    pub(super) fn find(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        definition: &Arc<KeyDefinition>,
        key: &UniqueKey,
        except: Option<&str>,
    ) -> Result<Option<String>, CassieError> {
        if rows.len() <= COMPARED_ROWS {
            return first_holding(rows.iter(), definition, key, except);
        }
        let known = self
            .directories
            .iter()
            .position(|directory| directory.definition.is(definition));
        let directory = if let Some(at) = known {
            // Statements resolve equal definitions of their own. Keeping the
            // current one makes this comparison cheap for its other rows.
            self.directories[at].definition = Arc::clone(definition);
            &self.directories[at]
        } else {
            self.build(rows, definition)?
        };
        let hash = directory.hasher.hash_one(key.encoded());
        let (Ok(at) | Err(at)) = directory
            .rows
            .search(|entry| entry.hash.cmp(&hash).then(Ordering::Greater));
        let candidates = directory
            .rows
            .iter_from(at)
            .take_while(|entry| entry.hash == hash)
            .map(|entry| &entry.row);
        first_holding(candidates, definition, key, except)
    }

    fn build(
        &mut self,
        rows: &SharedList<Arc<StagedRow>>,
        definition: &Arc<KeyDefinition>,
    ) -> Result<&KeyDirectory, CassieError> {
        // A changed table leaves the order of its former rule behind.
        self.directories
            .retain(|directory| directory.definition.shares_row_schema(definition));
        // Splitting a full chunk leaves two that are half full.
        let chunks = rows.len() / (SharedList::<KeyedRow>::CHUNK_ENTRIES / 2) + 1;
        self.reserve(
            sum(&[
                size_of::<KeyDirectory>(),
                chunks.saturating_mul(SharedList::<KeyedRow>::CHUNK_BYTES),
            ])?,
            write_memory::controls().as_ref(),
        )?;
        let mut directory = KeyDirectory {
            definition: Arc::clone(definition),
            hasher: RandomState::new(),
            rows: SharedList::default(),
        };
        for row in rows.iter() {
            directory.replace(None, Some(row))?;
        }
        self.directories.push(directory);
        self.release();
        Ok(self.directories.last().expect("built directory"))
    }

    /// Admits what `record` may need, before the rows change.
    pub(super) fn reserve_record(
        &mut self,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        if self.directories.is_empty() {
            return Ok(());
        }
        self.reserve(
            self.directories.len() * SharedList::<KeyedRow>::CHUNK_BYTES,
            controls,
        )
    }

    /// Follows a change of one staged row.
    pub(super) fn record(
        &mut self,
        removed: Option<&Arc<StagedRow>>,
        added: Option<&Arc<StagedRow>>,
    ) {
        if self.directories.is_empty() {
            return;
        }
        // Without its order, the next lookup by a rule evaluates every row
        // again and reports the failure where the row is being checked.
        self.directories
            .retain_mut(|directory| directory.replace(removed, added).is_ok());
        self.release();
    }

    pub(super) fn fork(
        &self,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        if self.directories.is_empty() {
            return Ok(Self::default());
        }
        let bytes = self.retained_bytes();
        let memory = match (controls, self.memory.as_ref()) {
            (Some(controls), _) => Some(controls.reserve_query_memory(bytes)?),
            (None, Some(memory)) => Some(memory.try_sibling(bytes)?),
            (None, None) => None,
        };
        Ok(Self {
            directories: self.directories.clone(),
            memory,
        })
    }

    fn retained_bytes(&self) -> usize {
        self.directories
            .iter()
            .map(|directory| size_of::<KeyDirectory>() + directory.rows.directory_bytes())
            .sum()
    }

    fn reserve(
        &mut self,
        bytes: usize,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        if let Some(memory) = self.memory.as_mut() {
            memory.try_grow(bytes)
        } else {
            self.memory = controls
                .map(|controls| {
                    controls.reserve_query_memory(sum(&[self.retained_bytes(), bytes])?)
                })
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
    fn replace(
        &mut self,
        removed: Option<&Arc<StagedRow>>,
        added: Option<&Arc<StagedRow>>,
    ) -> Result<(), CassieError> {
        let removed = self.keyed(removed)?;
        let added = self.keyed(added)?;
        if let Some(removed) = removed {
            if let Ok(at) = self.rows.search(|entry| entry.order(&removed)) {
                self.rows.remove(at);
            }
        }
        if let Some(added) = added {
            match self.rows.search(|entry| entry.order(&added)) {
                Ok(at) => drop(self.rows.replace(at, added)),
                Err(at) => self.rows.insert(at, added),
            }
        }
        Ok(())
    }

    fn keyed(&self, row: Option<&Arc<StagedRow>>) -> Result<Option<KeyedRow>, CassieError> {
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(self
            .definition
            .key_of_change(&row.change)?
            .map(|key| KeyedRow {
                hash: self.hasher.hash_one(key.encoded()),
                row: Arc::clone(row),
            }))
    }
}

impl KeyedRow {
    fn order(&self, other: &Self) -> Ordering {
        self.hash
            .cmp(&other.hash)
            .then_with(|| self.row.id.cmp(&other.row.id))
    }
}

fn first_holding<'a>(
    rows: impl Iterator<Item = &'a Arc<StagedRow>>,
    definition: &KeyDefinition,
    key: &UniqueKey,
    except: Option<&str>,
) -> Result<Option<String>, CassieError> {
    for row in rows {
        if except != Some(row.id.as_str())
            && definition.key_of_change(&row.change)?.as_ref() == Some(key)
        {
            return Ok(Some(row.id.clone()));
        }
    }
    Ok(None)
}

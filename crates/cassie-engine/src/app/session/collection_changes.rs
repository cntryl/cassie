//! One collection's staged rows in one version of a transaction.
//!
//! Versions share every row and every run of rows that neither has changed, so
//! a statement, a savepoint or a read takes its own version without copying
//! what was staged before it. Each version still reserves the memory of all its
//! rows, because any one of them can be the last to keep a row alive.

use std::mem::size_of;
use std::sync::Arc;

use cassie_core::types::packed_document::PackedDocument;
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use super::shared_list::{Position, SharedList};
use super::staged_keys::{KeyedRow, StagedKeys};
use super::staged_target::{PublishedTarget, StagedTarget};
use super::{CassieSession, Mutex, StagedWriteSnapshot, TransactionRowChange};
use crate::app::unique_rules::{KeyDefinition, UniqueKey};

type Rows = SharedList<Arc<StagedRow>>;

#[derive(Debug)]
pub(super) struct StagedRow {
    pub(super) id: String,
    pub(super) change: TransactionRowChange,
    /// How often the transaction has staged this row since an
    /// `INSERT ... ON CONFLICT` proposed it; 0 for every other row.
    proposal: u64,
    bytes: usize,
}

impl StagedRow {
    fn new(id: String, change: TransactionRowChange, proposal: u64) -> Result<Self, CassieError> {
        let bytes = Self::retained_bytes(id.capacity(), &change)?;
        Ok(Self {
            id,
            change,
            proposal,
            bytes,
        })
    }

    /// The `proposal` of what the transaction stages in place of this row.
    const fn next_proposal(&self) -> u64 {
        if self.proposal == 0 {
            0
        } else {
            self.proposal.saturating_add(1)
        }
    }

    /// The row with its shared header, its id and its payload.
    fn retained_bytes(id: usize, change: &TransactionRowChange) -> Result<usize, CassieError> {
        let payload = match change {
            TransactionRowChange::Upsert(payload) => payload.heap_bytes(),
            TransactionRowChange::Delete => 0,
        };
        Self::retained_payload_bytes(id, payload)
    }

    fn retained_payload_bytes(id: usize, payload: usize) -> Result<usize, CassieError> {
        sum(&[size_of::<Self>(), 2 * size_of::<usize>(), id, payload])
    }

    fn is_unchanged(before: &Arc<Self>, after: &Arc<Self>) -> bool {
        Arc::ptr_eq(before, after)
            || (before.proposal == after.proposal && before.change == after.change)
    }
}

#[derive(Debug, Default)]
pub(crate) struct CollectionChanges {
    rows: Rows,
    /// The rows without the list that orders them.
    row_bytes: usize,
    keys: Mutex<StagedKeys>,
    memory: Option<QueryMemoryReservation>,
    /// The table that the first of these rows was staged for.
    target: StagedTarget,
}

impl CollectionChanges {
    pub(super) const fn lacks_target(&self) -> bool {
        matches!(self.target, StagedTarget::Unrecorded)
    }

    pub(super) fn record_target(&mut self, target: StagedTarget) {
        self.target = target;
    }

    /// The table that COMMIT must still find published, if there is one.
    pub(crate) fn published_target(&self) -> Option<&PublishedTarget> {
        match &self.target {
            StagedTarget::Published(target) => Some(target),
            StagedTarget::Unrecorded | StagedTarget::Private => None,
        }
    }

    fn adopt_target(&mut self, other: &Self) {
        if self.lacks_target() {
            self.target = other.target.clone();
        }
    }

    pub(crate) const fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.rows.len() == 0
    }

    fn row(&self, id: &str) -> Option<&Arc<StagedRow>> {
        self.rows.get(|row| row.id.as_str().cmp(id))
    }

    pub(crate) fn get(&self, id: &str) -> Option<&TransactionRowChange> {
        self.row(id).map(|row| &row.change)
    }

    pub(crate) fn contains_key(&self, id: &str) -> bool {
        self.row(id).is_some()
    }

    /// How often row `id` has been staged since an `INSERT ... ON CONFLICT` of
    /// this transaction proposed it; 0 when none did.
    pub(crate) fn proposal_version(&self, id: &str) -> u64 {
        self.row(id).map_or(0, |row| row.proposal)
    }

    /// The staged rows in id order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &TransactionRowChange)> + '_ {
        self.rows.iter().map(|row| (&row.id, &row.change))
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &String> + '_ {
        self.rows.iter().map(|row| &row.id)
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &TransactionRowChange> + '_ {
        self.rows.iter().map(|row| &row.change)
    }

    /// The first staged row, in id order, that holds `key` under `definition`.
    pub(crate) fn row_with_key(
        &self,
        definition: &Arc<KeyDefinition>,
        key: &UniqueKey,
        except: Option<&str>,
    ) -> Result<Option<String>, CassieError> {
        if self.is_empty() {
            return Ok(None);
        }
        self.keys
            .lock()
            .find(&self.rows, self.memory.as_ref(), definition, key, except)
    }

    /// The staged rows that have a key under `definition`, in key order.
    pub(super) fn in_key_order(
        &self,
        definition: &Arc<KeyDefinition>,
    ) -> Result<SharedList<KeyedRow>, CassieError> {
        self.keys
            .lock()
            .in_key_order(&self.rows, self.memory.as_ref(), definition)
    }

    /// Everything this version keeps alive.
    pub(super) fn retained_bytes(&self) -> Result<usize, CassieError> {
        sum(&[
            Self::INLINE_BYTES,
            self.rows.directory_bytes(),
            self.row_bytes,
        ])
    }

    const INLINE_BYTES: usize = size_of::<Self>() + 2 * size_of::<usize>();

    /// Visits the id of every row that is staged differently in `base`.
    pub(super) fn try_for_each_difference<Error>(
        &self,
        base: &Self,
        mut visit: impl FnMut(&str) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.rows.differences(
            &base.rows,
            |before, after| before.id.cmp(&after.id),
            |before, after| match (before, after) {
                (Some(before), Some(after)) if StagedRow::is_unchanged(before, after) => Ok(()),
                (Some(row), _) | (None, Some(row)) => visit(&row.id),
                (None, None) => Ok(()),
            },
        )
    }

    /// This version's own copy, made now when another version shares it.
    pub(super) fn make_mut<'a>(
        owner: &'a mut Arc<Self>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<&'a mut Self, CassieError> {
        if Arc::get_mut(owner).is_none() {
            *owner = Arc::new(owner.fork(controls)?);
        }
        Ok(Arc::get_mut(owner).expect("private staged rows"))
    }

    fn fork(&self, controls: Option<&QueryExecutionControls>) -> Result<Self, CassieError> {
        if self.is_empty() {
            return Ok(Self {
                target: self.target.clone(),
                ..Self::default()
            });
        }
        let memory = self.sibling_memory(self.retained_bytes()?, controls)?;
        let keys = self.keys.lock().fork(memory.as_ref())?;
        Ok(Self {
            rows: self.rows.clone(),
            row_bytes: self.row_bytes,
            keys: Mutex::new(keys),
            memory,
            target: self.target.clone(),
        })
    }

    fn sibling_memory(
        &self,
        bytes: usize,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Option<QueryMemoryReservation>, CassieError> {
        match (controls, self.memory.as_ref()) {
            (Some(controls), _) => controls.reserve_query_memory(bytes).map(Some),
            (None, Some(memory)) => memory.try_sibling(bytes).map(Some),
            (None, None) => Ok(None),
        }
    }

    pub(super) fn insert(
        &mut self,
        id: String,
        change: TransactionRowChange,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        let row = StagedRow::new(id, change, 0)?;
        self.put(row.bytes, controls, || Arc::new(row))
    }

    /// Admits a document before packing it into a retained row.
    pub(super) fn insert_owned(
        &mut self,
        id: String,
        payload: serde_json::Value,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        let payload_bytes = PackedDocument::heap_bytes_for(&payload)?;
        let bytes = StagedRow::retained_payload_bytes(id.capacity(), payload_bytes)?;
        self.reserve(sum(&[bytes, Rows::CHUNK_BYTES])?, controls)?;
        let change = match TransactionRowChange::upsert_owned(payload) {
            Ok(change) => change,
            Err(error) => {
                self.release()?;
                return Err(error);
            }
        };
        let row = match StagedRow::new(id, change, 0) {
            Ok(row) => row,
            Err(error) => {
                self.release()?;
                return Err(error);
            }
        };
        self.put_reserved(row.bytes, || Arc::new(row))
    }

    /// Stages a new row that an `INSERT ... ON CONFLICT` proposes.
    pub(super) fn insert_proposal(
        &mut self,
        id: String,
        payload: &serde_json::Value,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        let row = StagedRow::new(id, TransactionRowChange::upsert(payload)?, 1)?;
        self.put(row.bytes, controls, || Arc::new(row))
    }

    /// Stages `id` as `other` has it.
    pub(super) fn copy_row_from(
        &mut self,
        other: &Self,
        id: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        self.adopt_target(other);
        match other.row(id) {
            Some(row) => self.put(row.bytes, controls, || Arc::clone(row)),
            None => self.remove(id),
        }
    }

    /// Stages the rows of `other` that are not staged here yet.
    pub(super) fn copy_missing_rows_from(
        &mut self,
        other: &Self,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        self.adopt_target(other);
        for row in other.rows.iter() {
            if !self.contains_key(&row.id) {
                self.put(row.bytes, controls, || Arc::clone(row))?;
            }
        }
        Ok(())
    }

    fn put(
        &mut self,
        bytes: usize,
        controls: Option<&QueryExecutionControls>,
        row: impl FnOnce() -> Arc<StagedRow>,
    ) -> Result<(), CassieError> {
        // A full chunk splits before the replaced row is released.
        self.reserve(sum(&[bytes, Rows::CHUNK_BYTES])?, controls)?;
        self.put_reserved(bytes, row)
    }

    fn put_reserved(
        &mut self,
        bytes: usize,
        row: impl FnOnce() -> Arc<StagedRow>,
    ) -> Result<(), CassieError> {
        let mut row = row();
        let position = self.rows.search(|other| other.id.cmp(&row.id));
        // A row that another version shares already has its count.
        if let (Ok(at), Some(row)) = (position, Arc::get_mut(&mut row)) {
            row.proposal = self.rows.at(at).next_proposal();
        }
        let keys = self.keys.get_mut().prepare(
            position.ok().map(|at| self.rows.at(at)),
            Some(&row),
            self.memory.as_ref(),
        )?;
        self.row_bytes += bytes;
        match position {
            Ok(at) => self.row_bytes -= self.rows.replace(at, row).bytes,
            Err(at) => self.rows.insert(at, row),
        }
        self.keys.get_mut().apply(keys);
        self.release()
    }

    pub(super) fn remove(&mut self, id: &str) -> Result<(), CassieError> {
        let Ok(at) = self.rows.search(|row| row.id.as_str().cmp(id)) else {
            return Ok(());
        };
        let removed = Some(self.rows.at(at));
        let keys = self
            .keys
            .get_mut()
            .prepare(removed, None, self.memory.as_ref())?;
        self.row_bytes -= self.rows.remove(at).bytes;
        self.keys.get_mut().apply(keys);
        self.release()
    }

    /// A version in which every payload carries `current` as `next`.
    pub(super) fn with_renamed_column(
        &self,
        current: &str,
        next: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        let names = self.len().checked_mul(next.len()).ok_or_else(overflow)?;
        let memory = self.sibling_memory(sum(&[self.retained_bytes()?, names])?, controls)?;
        let mut row_bytes = 0;
        let rows = self.rows.try_map(|row| {
            let row = match &row.change {
                TransactionRowChange::Upsert(payload) => {
                    let mut payload = payload.unpack().into_owned();
                    super::rename_payload_field(&mut payload, current, next);
                    Arc::new(StagedRow::new(
                        row.id.clone(),
                        TransactionRowChange::upsert(&payload)?,
                        row.proposal,
                    )?)
                }
                TransactionRowChange::Delete => Arc::clone(row),
            };
            row_bytes += row.bytes;
            Ok::<_, CassieError>(row)
        })?;
        let mut renamed = Self {
            rows,
            row_bytes,
            keys: Mutex::default(),
            memory,
            target: self.target.clone(),
        };
        renamed.release()?;
        Ok(renamed)
    }

    fn reserve(
        &mut self,
        bytes: usize,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        if let Some(memory) = self.memory.as_mut() {
            memory.try_grow(bytes)?;
        } else if let Some(controls) = controls {
            self.memory =
                Some(controls.reserve_query_memory(sum(&[self.retained_bytes()?, bytes])?)?);
        }
        Ok(())
    }

    /// Gives back what the last change did not keep.
    fn release(&mut self) -> Result<(), CassieError> {
        let retained = self.retained_bytes()?;
        if let Some(memory) = self.memory.as_mut() {
            memory.shrink_to(retained.min(memory.bytes()));
        }
        Ok(())
    }
}

impl PartialEq for CollectionChanges {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

/// Walks one version of a collection's staged rows in id order.
#[derive(Debug)]
pub(crate) struct StagedRowCursor {
    changes: Accounted<Arc<CollectionChanges>>,
    next: Position,
}

impl StagedRowCursor {
    /// Keeps the rows that `session` has staged now. Without a session, or
    /// without staged rows, the cursor is empty.
    ///
    /// # Errors
    ///
    /// Returns a resource-limit error when the rows exceed the query budget.
    pub(crate) fn open(
        session: Option<&CassieSession>,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        let snapshot = session.map_or_else(StagedWriteSnapshot::default, |session| {
            session.staged_write_snapshot(collection)
        });
        let bytes = if snapshot.is_empty() {
            0
        } else {
            snapshot.retained_bytes()?
        };
        Ok(Self {
            changes: Accounted::try_new(controls, bytes, || snapshot.shared_changes())?,
            next: Position::default(),
        })
    }

    /// Leaves out every staged row that is not one of `rows`.
    ///
    /// # Errors
    ///
    /// Returns a resource-limit error when the rows exceed the query budget.
    pub(crate) fn restrict_to(
        &mut self,
        rows: &cassie_storage::adapter::NamedRows,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if self.changes().is_empty() {
            return Ok(());
        }
        let mut named = CollectionChanges::default();
        for id in rows.ids() {
            named.copy_row_from(self.changes(), id, Some(controls))?;
        }
        self.changes = Accounted::try_new(controls, 0, || Arc::new(named))?;
        Ok(())
    }

    /// Every staged row, whether or not the cursor has passed it.
    pub(crate) fn changes(&self) -> &CollectionChanges {
        self.changes.get()
    }

    /// Whether any staged row has not been taken yet.
    pub(crate) fn has_pending(&self) -> bool {
        self.peek_id().is_some()
    }

    /// The id of the next staged row.
    pub(crate) fn peek_id(&self) -> Option<&str> {
        let (row, _) = self.changes.get().rows.entry_from(self.next)?;
        Some(&row.id)
    }

    /// Takes the next staged row, handing its id and payload (`None` for a
    /// delete) to `read`.
    pub(crate) fn take_next<R>(
        &mut self,
        read: impl FnOnce(&str, Option<&PackedDocument>) -> R,
    ) -> Option<R> {
        let (row, next) = self.changes.get().rows.entry_from(self.next)?;
        self.next = next;
        let payload = match &row.change {
            TransactionRowChange::Upsert(payload) => Some(payload),
            TransactionRowChange::Delete => None,
        };
        Some(read(&row.id, payload))
    }
}

pub(super) fn sum(parts: &[usize]) -> Result<usize, CassieError> {
    parts
        .iter()
        .try_fold(0_usize, |total, part| total.checked_add(*part))
        .ok_or_else(overflow)
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("transaction write memory accounting overflow".to_owned())
}

#[cfg(test)]
#[path = "collection_changes_tests.rs"]
mod tests;

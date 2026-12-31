//! Rows of one collection read by id, several storage keys at a time.

use std::collections::VecDeque;
use std::sync::Arc;

use bytes::Bytes;

use super::read_ahead::ReadAhead;
use super::{CassieError, DocumentRef, Midge, RowSchema};
use crate::adapter::{DataReadTransaction, StorageRequestContext};

#[cfg(any(test, feature = "storage-test-hooks"))]
thread_local! {
    static ROW_READ_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Takes the number of storage calls that read rows by id on this thread.
#[cfg(any(test, feature = "storage-test-hooks"))]
#[doc(hidden)]
#[must_use]
pub fn take_row_read_calls_for_test() -> usize {
    ROW_READ_CALLS.take()
}

pub(super) fn count_row_read_call() {
    #[cfg(any(test, feature = "storage-test-hooks"))]
    ROW_READ_CALLS.with(|calls| calls.set(calls.get() + 1));
}

/// Reads the rows of queued ids, in queue order, from one snapshot. The rows
/// of a column table are read one at a time.
pub struct DocumentBatchReader<'a> {
    midge: Arc<Midge>,
    collection: String,
    row_schema: RowSchema,
    column_store: bool,
    tx: DataReadTransaction,
    ahead: ReadAhead,
    queued: VecDeque<&'a str>,
    fetched: VecDeque<(&'a str, Option<Bytes>)>,
}

impl Midge {
    /// Opens reads by id of `collection` for the current statement.
    ///
    /// # Errors
    /// Returns a storage error when the row schema, the storage mode or the
    /// read transaction cannot be opened.
    pub fn open_document_batch_reader<'a>(
        self: &Arc<Self>,
        collection: &str,
    ) -> Result<DocumentBatchReader<'a>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let row_schema = self.row_schema(&collection)?;
        let column_store = self.collection_uses_column_store(&collection)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        Ok(DocumentBatchReader {
            midge: Arc::clone(self),
            collection,
            row_schema,
            column_store,
            tx,
            ahead: ReadAhead::new(),
            queued: VecDeque::new(),
            fetched: VecDeque::new(),
        })
    }
}

impl<'a> DocumentBatchReader<'a> {
    /// Adds a row to read after the rows already queued.
    pub fn queue(&mut self, id: &'a str) {
        self.queued.push_back(id);
    }

    /// The row of the next queued id, or `None` when that row does not exist.
    ///
    /// Rows are read ahead only while `controls` admits their stored bytes
    /// without evicting another owner. Otherwise each row is read on its own.
    ///
    /// # Errors
    /// Returns a storage or decode error, or an error when no id is queued.
    pub fn next(
        &mut self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<DocumentRef>, CassieError> {
        if self.ahead.give_back(Some(controls)) {
            for (id, _) in self.fetched.drain(..).rev() {
                self.queued.push_front(id);
            }
        }
        if self.fetched.is_empty() && !self.column_store {
            self.fetch(controls)?;
        }
        if self.fetched.is_empty() {
            let id = self.queued.pop_front().ok_or_else(no_queued_row)?;
            return self.midge.document_from_tx(
                &self.tx,
                &self.collection,
                id,
                &self.row_schema,
                self.column_store,
            );
        }
        let (id, raw) = self.fetched.pop_front().ok_or_else(no_queued_row)?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        self.ahead.release(raw.len());
        let payload = crate::adapter::decode_row_with_hooks(
            &self.row_schema,
            &raw,
            &self.midge.value_hooks(),
        )?;
        Ok(Some(DocumentRef {
            id: id.to_owned(),
            payload,
        }))
    }

    /// Reads the next rows ahead, or none when the next row is read on its own.
    fn fetch(&mut self, controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
        let queued = self.queued.len();
        let rows = self.ahead.rows(Some(controls), queued);
        if queued < 2 || (rows == 1 && self.ahead.knows_row_size()) {
            return Ok(());
        }
        let mut ahead = std::mem::replace(&mut self.ahead, ReadAhead::new());
        let size = |raw: &Option<Bytes>| raw.as_ref().map_or(0, Bytes::len);
        let raw = ahead.read(Some(controls), rows, size, || self.read_rows(rows));
        self.ahead = ahead;
        let raw = raw?;
        self.fetched.extend(self.queued.drain(..raw.len()).zip(raw));
        Ok(())
    }

    /// The stored bytes of the next `rows` queued ids.
    fn read_rows(&self, rows: usize) -> Result<Vec<Option<Bytes>>, CassieError> {
        let ids = self.queued.iter().copied().take(rows);
        let relation = self.row_schema.relation_id;
        let mut raw = self.read_keys(ids.map(|id| Midge::row_key(relation, id)))?;
        let missing = (0..rows).filter(|row| raw[*row].is_none());
        let missing = missing.collect::<Vec<_>>();
        if !missing.is_empty() {
            let keys = missing
                .iter()
                .map(|row| Midge::doc_key(&self.collection, self.queued[*row]));
            for (row, value) in missing.iter().zip(self.read_keys(keys)?) {
                raw[*row] = value;
            }
        }
        Ok(raw)
    }

    fn read_keys(
        &self,
        keys: impl Iterator<Item = Vec<u8>>,
    ) -> Result<Vec<Option<Bytes>>, CassieError> {
        let keys = keys.collect::<Vec<_>>();
        let keys = keys.iter().map(Vec::as_slice).collect::<Vec<_>>();
        count_row_read_call();
        self.tx.batch_get(&keys).map_err(CassieError::from)
    }
}

fn no_queued_row() -> CassieError {
    CassieError::Execution("document batch reader has no queued row".to_owned())
}

#[cfg(test)]
#[path = "point_batch_tests.rs"]
mod tests;

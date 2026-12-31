//! The stored rows that a write batch replaces or deletes, read several at a
//! time.

use std::collections::{HashSet, VecDeque};

use bytes::Bytes;

use super::read_ahead::ReadAhead;
use super::{CassieError, DocumentWriteBatchContext, ExistingDocumentState, Midge, PreparedWrite};
use crate::adapter::statement_read::NativeRequestControls;
use crate::adapter::{AdapterTransaction, NativePublicationControlScope, StorageRequestContext};

/// The values under the current and the old-format key of a row.
type StoredRow = [Option<Bytes>; 2];

#[cfg(test)]
thread_local! {
    static LOOKUP_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_lookup_call() {
    #[cfg(test)]
    LOOKUP_CALLS.set(LOOKUP_CALLS.get() + 1);
}

/// Reads the stored row of each write of a batch, in the order of the writes.
///
/// A storage call reads the rows of several writes, but never of two writes to
/// the same row: the second has to see what the first one staged.
pub(super) struct ExistingRows {
    controls: Option<StorageRequestContext<'static>>,
    ahead: ReadAhead,
    fetched: VecDeque<StoredRow>,
}

impl ExistingRows {
    pub(super) fn new() -> Self {
        let request = NativePublicationControlScope::current_request_controls();
        Self {
            controls: request.as_ref().map(NativeRequestControls::context),
            ahead: ReadAhead::new(),
            fetched: VecDeque::new(),
        }
    }

    /// The stored state of row `id`. `rest` holds the writes that follow it.
    pub(super) fn next<A>(
        &mut self,
        tx: &AdapterTransaction,
        collection: &str,
        context: &DocumentWriteBatchContext<A>,
        id: &str,
        rest: &[PreparedWrite<'_>],
    ) -> Result<ExistingDocumentState, CassieError> {
        if context.uses_column_store {
            return existing_column_row(tx, collection, context, id);
        }
        if self.ahead.give_back(self.controls.as_ref()) {
            self.fetched.clear();
        }
        // Rows are read one at a time until one was found: new rows have
        // nothing to read ahead.
        if self.fetched.is_empty() && self.ahead.knows_row_size() {
            let rows = self.ahead.rows(self.controls.as_ref(), rest.len() + 1);
            if rows > 1 {
                let ids = std::iter::once(id).chain(rest.iter().map(|write| write.id));
                self.fetch(tx, collection, context, ids.take(rows))?;
            }
        }
        let row = if let Some(row) = self.fetched.pop_front() {
            self.ahead.release(stored_bytes(&row));
            row
        } else {
            count_lookup_call();
            let current = tx.get(&Midge::row_key(context.row_schema.relation_id, id));
            let legacy = tx.get(&Midge::doc_key(collection, id));
            let row = [
                current.map_err(CassieError::from)?,
                legacy.map_err(CassieError::from)?,
            ];
            self.ahead.learn(stored_bytes(&row));
            row
        };
        existing_row_state(tx, context, &row)
    }

    fn fetch<'w, A>(
        &mut self,
        tx: &AdapterTransaction,
        collection: &str,
        context: &DocumentWriteBatchContext<A>,
        ids: impl Iterator<Item = &'w str>,
    ) -> Result<(), CassieError> {
        let mut seen = HashSet::new();
        let ids = ids.take_while(|id| seen.insert(*id)).collect::<Vec<_>>();
        let relation = context.row_schema.relation_id;
        let read = || {
            let current = ids.iter().map(|id| Midge::row_key(relation, id));
            let legacy = ids.iter().map(|id| Midge::doc_key(collection, id));
            let keys = current.chain(legacy).collect::<Vec<_>>();
            let keys = keys.iter().map(Vec::as_slice).collect::<Vec<_>>();
            count_lookup_call();
            let mut current = tx.batch_get(&keys).map_err(CassieError::from)?;
            let legacy = current.split_off(ids.len());
            let rows = current.into_iter().zip(legacy);
            Ok(rows.map(|(current, legacy)| [current, legacy]).collect())
        };
        let controls = self.controls.as_ref();
        let rows = self.ahead.read(controls, ids.len(), stored_bytes, read)?;
        self.fetched.extend(rows);
        Ok(())
    }
}

fn stored_bytes(row: &StoredRow) -> usize {
    row.iter().flatten().map(Bytes::len).sum()
}

fn existing_row_state<A>(
    tx: &AdapterTransaction,
    context: &DocumentWriteBatchContext<A>,
    [current, legacy]: &StoredRow,
) -> Result<ExistingDocumentState, CassieError> {
    let payload =
        match current.as_ref().or(legacy.as_ref()) {
            Some(raw) if context.needs_existing_payload => Some(
                crate::adapter::decode_row_with_hooks(&context.row_schema, raw, tx.value_hooks())?,
            ),
            _ => None,
        };
    Ok(ExistingDocumentState {
        payload,
        row_exists: current.is_some(),
        legacy_exists: legacy.is_some(),
    })
}

fn existing_column_row<A>(
    tx: &AdapterTransaction,
    collection: &str,
    context: &DocumentWriteBatchContext<A>,
    id: &str,
) -> Result<ExistingDocumentState, CassieError> {
    let legacy_key = Midge::doc_key(collection, id);
    let foreign = if tx
        .get(&Midge::row_key(context.row_schema.relation_id, id))
        .map_err(CassieError::from)?
        .is_some()
    {
        Some("row blob")
    } else if tx.get(&legacy_key).map_err(CassieError::from)?.is_some() {
        Some("legacy document")
    } else {
        None
    };
    if let Some(kind) = foreign {
        return Err(crate::adapter::column_store::validation::corrupt_row(
            collection,
            id,
            &format!("{kind} key exists for a column-authoritative row"),
        ));
    }
    let payload = if context.needs_existing_payload {
        Midge::load_column_store_document_from_tx(tx, collection, id, &context.row_schema)?
    } else {
        None
    };
    let row_exists = if context.needs_existing_payload {
        payload.is_some()
    } else {
        tx.get(&Midge::column_store_row_key(
            context.row_schema.relation_id,
            id,
        ))
        .map_err(CassieError::from)?
        .is_some()
    };
    let legacy_exists = tx.get(&legacy_key).map_err(CassieError::from)?.is_some();
    Ok(ExistingDocumentState {
        payload,
        row_exists,
        legacy_exists,
    })
}

#[cfg(test)]
#[path = "existing_rows_tests.rs"]
mod tests;

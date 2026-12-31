//! Rows a statement reads by id, several stored rows at a time.

use std::collections::VecDeque;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{DocumentBatchReader, QueryStorageRequest, DOCUMENT_BATCH_ROWS};

use super::super::{Cassie, CassieSession, DocumentRef};

/// Reads the rows of `ids` one after the other, each as
/// [`Cassie::get_document_for_session`] reads it.
pub(crate) struct SessionRowsById<'a, I> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    collection: &'a str,
    ids: I,
    /// The ids read ahead, and whether the session changed their rows.
    ahead: VecDeque<(&'a str, bool)>,
    stored: Option<DocumentBatchReader<'a>>,
}

impl Cassie {
    pub(crate) fn rows_by_id_for_session<'a, I: Iterator<Item = &'a str>>(
        &'a self,
        session: Option<&'a CassieSession>,
        collection: &'a str,
        ids: I,
    ) -> SessionRowsById<'a, I> {
        SessionRowsById {
            cassie: self,
            session,
            collection,
            ids,
            ahead: VecDeque::new(),
            stored: None,
        }
    }
}

impl<'a, I: Iterator<Item = &'a str>> SessionRowsById<'a, I> {
    /// The row of the next id, or `None` when that row does not exist.
    pub(crate) fn next(
        &mut self,
        controls: &QueryExecutionControls,
    ) -> Result<Option<DocumentRef>, CassieError> {
        if self.ahead.is_empty() {
            self.read_ahead()?;
        }
        let (id, changed) = self
            .ahead
            .pop_front()
            .ok_or_else(|| CassieError::Execution("no row id is left to read".to_owned()))?;
        if changed {
            return self
                .cassie
                .get_document_for_session(self.session, self.collection, id);
        }
        let stored = self
            .stored
            .as_mut()
            .ok_or_else(|| CassieError::Execution("row reader is not open".to_owned()))?;
        let mut document = stored.next(&controls.storage_request())?;
        if let Some(row) = document.as_mut() {
            self.cassie
                .restore_retained_defaults_for(self.session, self.collection, row)?;
        }
        Ok(document)
    }

    fn read_ahead(&mut self) -> Result<(), CassieError> {
        let writer = self
            .session
            .filter(|session| session.has_collection_changes(self.collection));
        for id in self.ids.by_ref().take(DOCUMENT_BATCH_ROWS) {
            let changed = writer
                .is_some_and(|session| session.read_document_change(self.collection, id).is_some());
            if !changed {
                let stored = match &mut self.stored {
                    Some(stored) => stored,
                    closed => closed.insert(
                        self.cassie
                            .midge
                            .open_document_batch_reader(self.collection)?,
                    ),
                };
                stored.queue(id);
            }
            self.ahead.push_back((id, changed));
        }
        Ok(())
    }
}

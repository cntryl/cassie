use super::{
    BTreeMap, Cassie, CassieSession, DocumentRef, RowDecode, StagedWriteSnapshot,
    TransactionRowChange,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

#[path = "document_scans/retained_columns.rs"]
mod retained_columns;
#[path = "document_scans/session_cursor.rs"]
mod session_cursor;

pub(crate) use session_cursor::SessionRowCursor;

impl Cassie {
    /// Point lookups also read the retained heap, including the target rows
    /// reloaded for UPDATE after row ownership has been acquired.
    pub(super) fn restore_retained_defaults(
        &self,
        collection: &str,
        document: &mut DocumentRef,
    ) -> Result<(), CassieError> {
        let Some(controls) =
            crate::midge::adapter::PublicationControlScope::current_query_controls()
        else {
            return Ok(());
        };
        if let Some(columns) = retained_columns::AddedColumns::for_snapshot(
            self,
            collection,
            &RowDecode::Full,
            &controls,
        )? {
            columns.fill_missing(&mut document.payload);
        }
        Ok(())
    }

    pub(crate) fn open_session_row_cursor(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        decode: RowDecode,
        controls: &QueryExecutionControls,
    ) -> Result<Option<SessionRowCursor>, CassieError> {
        self.open_session_row_cursor_with_traversal(
            session,
            collection,
            decode,
            cassie_storage::adapter::RowTraversal::CompleteSource,
            controls,
        )
    }

    pub(crate) fn open_session_row_cursor_with_traversal(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        decode: RowDecode,
        traversal: cassie_storage::adapter::RowTraversal<'_>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<SessionRowCursor>, CassieError> {
        let Some(persisted) =
            self.midge
                .open_row_cursor_with_traversal(collection, decode.clone(), traversal)?
        else {
            return Ok(None);
        };
        let added_columns =
            if session.is_some_and(|session| session.transaction_catalog_snapshot().is_some()) {
                retained_columns::AddedColumns::for_snapshot(self, collection, &decode, controls)?
            } else {
                None
            };
        let mut cursor = SessionRowCursor::new(session, collection, persisted, decode, controls)?;
        cursor.added_columns = added_columns;
        if let cassie_storage::adapter::RowTraversal::Named(rows) = traversal {
            cursor.restrict_to(rows, controls)?;
        }
        Ok(Some(cursor))
    }

    pub(crate) fn scan_documents_batched_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        batch_size: usize,
    ) -> Result<Vec<Vec<DocumentRef>>, CassieError> {
        self.scan_documents_batched_for_session_limit(session, collection, batch_size, None)
    }

    pub(crate) fn scan_documents_batched_for_session_limit(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        batch_size: usize,
        limit: Option<usize>,
    ) -> Result<Vec<Vec<DocumentRef>>, CassieError> {
        let staged = session.map_or_else(StagedWriteSnapshot::default, |session| {
            session.staged_write_snapshot(collection)
        });
        if staged.is_empty() {
            return Ok(self.midge.scan_rows_batched_limit(
                collection,
                batch_size,
                RowDecode::Full,
                limit,
            )?);
        }

        let mut rows = self
            .midge
            .scan_documents(collection)?
            .into_iter()
            .map(|document| (document.id.clone(), document))
            .collect::<BTreeMap<_, _>>();

        for (id, change) in staged.ordered_changes().iter() {
            match change {
                TransactionRowChange::Upsert(payload) => {
                    let document = DocumentRef {
                        id: id.clone(),
                        payload: payload.unpack().into_owned(),
                    };
                    rows.insert(id.clone(), document);
                }
                TransactionRowChange::Delete => {
                    rows.remove(id);
                }
            }
        }

        let batch_size = batch_size.max(1);
        let mut batches = Vec::new();
        let mut current = Vec::with_capacity(batch_size);
        let limit = limit.unwrap_or(usize::MAX);
        for document in rows.into_values().take(limit) {
            current.push(document);
            if current.len() >= batch_size {
                batches.push(current);
                current = Vec::with_capacity(batch_size);
            }
        }
        if !current.is_empty() {
            batches.push(current);
        }

        Ok(batches)
    }
}

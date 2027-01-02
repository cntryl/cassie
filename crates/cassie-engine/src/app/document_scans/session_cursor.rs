use cassie_core::types::packed_document::PackedDocument;
use cassie_storage::adapter::QueryStorageRequest;
use std::cmp::Ordering;
use std::mem::size_of;

use cassie_runtime::controls::{QueryExecutionControls, SourceReadKind};
use cassie_storage::adapter::{AccountedDocument, DocumentRef, Midge, MidgeRowCursor, RowDecode};

use super::super::vector_helpers::project_payload_fields;
use super::super::{CassieSession, StagedRowCursor};
use cassie_runtime::CassieError;

#[derive(Debug)]
enum StagedProjection {
    Full,
    Fields(Vec<String>),
}

/// Merge-walks one stable transaction snapshot with the persisted row-ID ordering.
pub(crate) struct SessionRowCursor {
    persisted: MidgeRowCursor,
    persisted_pending: Option<AccountedDocument>,
    pub(super) added_columns: Option<super::retained_columns::AddedColumns>,
    staged: StagedRowCursor,
    projection: StagedProjection,
}

impl std::fmt::Debug for SessionRowCursor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionRowCursor")
            .field("persisted", &self.persisted)
            .field("has_persisted_pending", &self.persisted_pending.is_some())
            .field("staged_rows", &self.staged.changes().len())
            .field("next_staged", &self.staged.peek_id())
            .finish_non_exhaustive()
    }
}

impl SessionRowCursor {
    pub(crate) fn prepare_finished_input(&mut self) -> Option<(u32, u64, u32, u64)> {
        if self.added_columns.is_some()
            || self.persisted_pending.is_some()
            || !self.staged.changes().is_empty()
        {
            return None;
        }
        self.persisted.prepare_finished_input()
    }

    pub(crate) fn finished_input_exhausted(&self) -> bool {
        self.persisted.finished_input_exhausted()
            && self.persisted_pending.is_none()
            && self.staged.changes().is_empty()
    }

    /// Lets the persisted column-table side skip segments the filter excludes.
    /// Staged rows are merged from the session and are never skipped.
    pub(crate) fn set_column_pruning(
        &mut self,
        midge: &Midge,
        filter: &cassie_storage::adapter::ColumnBatchScanFilter,
    ) {
        self.persisted.set_column_pruning(midge, filter);
    }

    /// Makes a cursor that nobody has read yet return only `rows`, when the
    /// table has rows that can be read by their ids.
    pub(super) fn restrict_to(
        &mut self,
        rows: &std::sync::Arc<cassie_storage::adapter::NamedRows>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if self.persisted.restrict_to(std::sync::Arc::clone(rows)) {
            self.staged.restrict_to(rows, controls)?;
        }
        Ok(())
    }

    pub(super) fn new(
        session: Option<&CassieSession>,
        collection: &str,
        persisted: MidgeRowCursor,
        decode: RowDecode,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        let staged = StagedRowCursor::open(session, collection, controls)?;
        let projection = match decode {
            RowDecode::Full => StagedProjection::Full,
            RowDecode::Projected(fields) | RowDecode::ProjectedHistorical(fields) => {
                StagedProjection::Fields(fields)
            }
        };
        Ok(Self {
            persisted,
            persisted_pending: None,
            added_columns: None,
            staged,
            projection,
        })
    }

    pub(crate) fn next_typed_documents(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &QueryExecutionControls,
    ) -> Result<Vec<AccountedDocument>, CassieError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        if self.added_columns.is_none()
            && self.persisted_pending.is_none()
            && self.staged.changes().is_empty()
        {
            if let Some(page) = self.persisted.try_next_typed_documents(
                midge,
                limit,
                &controls.storage_request(),
            )? {
                self.record_source_page(controls, page.len());
                return Ok(page);
            }
        }
        self.next_accounted_documents(midge, limit, controls)
    }

    /// Typed lanes straight from persisted row blobs, only while no staged
    /// change or lookahead could interleave. `None` declines without advancing.
    pub(crate) fn try_next_lanes(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &QueryExecutionControls,
        filter: Option<(&str, std::ops::RangeInclusive<i64>)>,
    ) -> Result<Option<cassie_storage::adapter::LanePage>, CassieError> {
        if self.added_columns.is_some()
            || self.persisted_pending.is_some()
            || !self.staged.changes().is_empty()
        {
            return Ok(None);
        }
        let request = controls.storage_request();
        let result = if let Some((field, bounds)) = filter {
            self.persisted
                .try_next_lanes_with_integer_filter(midge, limit, &request, field, bounds)
        } else {
            self.persisted.try_next_lanes(midge, limit, &request)
        };
        let page = result?;
        if let Some(page) = &page {
            self.record_source_page(controls, page.examined_rows());
        }
        Ok(page)
    }

    /// Typed lanes for the persisted rows named by `ids`, only while no staged
    /// change or lookahead could interleave. `None` declines without advancing.
    pub(crate) fn try_lanes_for_ids(
        &mut self,
        midge: &Midge,
        ids: &[String],
        controls: &QueryExecutionControls,
    ) -> Result<Option<cassie_storage::adapter::LanePage>, CassieError> {
        if self.added_columns.is_some()
            || self.persisted_pending.is_some()
            || !self.staged.changes().is_empty()
        {
            return Ok(None);
        }
        let page = self
            .persisted
            .try_lanes_for_ids(midge, ids, &controls.storage_request())?;
        if let Some(page) = &page {
            controls
                .statement_work()
                .record_source_page(SourceReadKind::NamedHeap, page.examined_rows());
        }
        Ok(page)
    }

    pub(crate) fn next_accounted_documents(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &QueryExecutionControls,
    ) -> Result<Vec<AccountedDocument>, CassieError> {
        let documents = self.read_document_page(midge, limit, controls)?;
        if limit != 0 {
            self.record_source_page(controls, documents.len());
        }
        Ok(documents)
    }

    fn read_document_page(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &QueryExecutionControls,
    ) -> Result<Vec<AccountedDocument>, CassieError> {
        if self.added_columns.is_none()
            && self.persisted_pending.is_none()
            && self.staged.changes().is_empty()
        {
            return Ok(self.persisted.next_accounted_rows(
                midge,
                limit,
                &controls.storage_request(),
            )?);
        }
        let mut output = Vec::new();
        while output.len() < limit {
            let Some(document) = self.read_document(midge, controls)? else {
                break;
            };
            push_accounted_document(&mut output, document)?;
        }
        Ok(output)
    }

    /// Returns the next visible row in identity order. A staged change
    /// replaces or deletes its persisted counterpart. Skipped deletes do not
    /// end the stream, and cancellation is checked before advancing either side.
    /// A row may contain SQL NULL fields. `None` signals cursor exhaustion.
    pub(crate) fn next_accounted_document(
        &mut self,
        midge: &Midge,
        controls: &QueryExecutionControls,
    ) -> Result<Option<AccountedDocument>, CassieError> {
        let document = self.read_document(midge, controls)?;
        self.record_source_page(controls, usize::from(document.is_some()));
        Ok(document)
    }

    fn record_source_page(&self, controls: &QueryExecutionControls, rows: usize) {
        controls
            .statement_work()
            .record_source_page(self.persisted.source_read_kind(), rows);
    }

    fn read_document(
        &mut self,
        midge: &Midge,
        controls: &QueryExecutionControls,
    ) -> Result<Option<AccountedDocument>, CassieError> {
        loop {
            check_controls(controls)?;
            if self.persisted_pending.is_none() {
                let persisted = self
                    .persisted
                    .next_accounted_document(midge, &controls.storage_request())?;
                self.persisted_pending = match (&self.added_columns, persisted) {
                    (Some(columns), Some(document)) => Some(columns.restore(&document, controls)?),
                    (_, document) => document,
                };
            }
            let persisted_id = self.persisted_pending.as_ref().map(AccountedDocument::id);
            let staged_id = self.staged.peek_id();

            match (persisted_id, staged_id) {
                (None, None) => return Ok(None),
                (Some(_), None) => return Ok(self.persisted_pending.take()),
                (None, Some(_)) => {}
                (Some(persisted_id), Some(staged_id)) => match persisted_id.cmp(staged_id) {
                    Ordering::Less => return Ok(self.persisted_pending.take()),
                    Ordering::Greater => {}
                    Ordering::Equal => drop(self.persisted_pending.take()),
                },
            }

            if let Some(document) = self.take_staged_document(controls)? {
                return Ok(Some(document));
            }
        }
    }

    fn take_staged_document(
        &mut self,
        controls: &QueryExecutionControls,
    ) -> Result<Option<AccountedDocument>, CassieError> {
        let Self {
            staged, projection, ..
        } = self;
        staged
            .take_next(|id, payload| {
                payload
                    .map(|payload| staged_document(id, payload, projection, controls))
                    .transpose()
            })
            .unwrap_or(Ok(None))
    }
}

fn staged_document(
    id: &str,
    payload: &PackedDocument,
    projection: &StagedProjection,
    controls: &QueryExecutionControls,
) -> Result<AccountedDocument, CassieError> {
    let retained_bytes = staged_document_retained_bytes(id, payload, projection)?;
    AccountedDocument::try_build(&controls.storage_request(), retained_bytes, || {
        let payload = match projection {
            StagedProjection::Full => payload.unpack().into_owned(),
            StagedProjection::Fields(fields) => project_payload_fields(&payload.unpack(), fields),
        };
        Ok(DocumentRef {
            id: id.to_string(),
            payload,
        })
    })
    .map_err(CassieError::from)
}

fn push_accounted_document(
    documents: &mut Vec<AccountedDocument>,
    document: AccountedDocument,
) -> Result<(), CassieError> {
    // Each document already reserves its inline slot. Exact growth avoids retaining
    // additional slots outside those guards, including on a final one-row page.
    documents.try_reserve_exact(1).map_err(|error| {
        CassieError::ResourceLimit(format!("unable to retain controlled session page: {error}"))
    })?;
    documents.push(document);
    Ok(())
}

fn staged_document_retained_bytes(
    id: &str,
    payload: &PackedDocument,
    projection: &StagedProjection,
) -> Result<usize, CassieError> {
    let projection_names = match projection {
        StagedProjection::Full => 0,
        StagedProjection::Fields(fields) => fields.iter().try_fold(0usize, |bytes, field| {
            bytes
                .checked_add(field.len())
                .ok_or_else(accounting_overflow)
        })?,
    };
    [
        size_of::<AccountedDocument>(),
        id.len(),
        payload.unpacked_bytes(),
        projection_names,
    ]
    .into_iter()
    .try_fold(0usize, |bytes, retained| {
        bytes.checked_add(retained).ok_or_else(accounting_overflow)
    })
}

fn accounting_overflow() -> CassieError {
    CassieError::ResourceLimit("staged cursor retained memory accounting overflow".to_owned())
}

fn check_controls(controls: &QueryExecutionControls) -> Result<(), CassieError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use cassie_storage::adapter::QueryStorageRequest;
    use std::cell::Cell;
    use std::time::Instant;

    use crate::config::CassieRuntimeLimits;
    use crate::types::{DataType, FieldSchema, Schema};
    use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
    use cassie_runtime::controls::QueryCancellationHandle;

    use super::{
        staged_document_retained_bytes, AccountedDocument, CassieSession, DocumentRef, Midge,
        RowDecode, SessionRowCursor, StagedProjection,
    };
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;

    const TABLE: &str = "typed_session";

    fn typed_table() -> Midge {
        let midge = Midge::new_in_memory("postgres").expect("memory fixture");
        midge.ensure_families_ready().expect("families");
        midge
            .create_collection(
                TABLE,
                Schema {
                    fields: vec![FieldSchema {
                        name: "label".to_owned(),
                        data_type: DataType::Text,
                        nullable: true,
                    }],
                },
            )
            .expect("table");
        midge
    }

    fn typed_fixture() -> Midge {
        let midge = typed_table();
        for (id, value) in [("b", "before"), ("c", "removed"), ("z", "last")] {
            midge
                .put_document(
                    TABLE,
                    Some(id.to_owned()),
                    serde_json::json!({"label":value}),
                )
                .expect("persisted");
        }
        midge
    }

    fn typed_cursor(
        midge: &Midge,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
    ) -> SessionRowCursor {
        let decode = RowDecode::ProjectedHistorical(vec!["label".to_owned()]);
        let source = midge
            .open_row_cursor(TABLE, decode.clone())
            .expect("open")
            .expect("heap");
        SessionRowCursor::new(session, TABLE, source, decode, controls).expect("session cursor")
    }

    #[test]
    fn should_merge_the_original_staged_changes_across_typed_page_requests() {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let midge = typed_fixture();
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        let session = CassieSession::new("postgres".to_owned(), None);
        session.begin_transaction(None).expect("transaction");
        for (id, value) in [("a", "earlier"), ("b", "updated"), ("d", "later")] {
            session
                .stage_document_write(
                    TABLE,
                    id.to_owned(),
                    &serde_json::json!({"label":value, "other":1}),
                )
                .expect("stage");
        }
        session
            .stage_document_delete(TABLE, "c".to_owned())
            .expect("delete");
        let mut cursor = typed_cursor(&midge, Some(&session), &controls);

        // Act
        let first = cursor
            .next_typed_documents(&midge, 1, &controls)
            .expect("first");
        let pending = cursor
            .persisted_pending
            .as_ref()
            .map(|row| row.id().to_owned());
        session
            .stage_document_delete(TABLE, "b".to_owned())
            .expect("later change");
        let rest = cursor
            .next_typed_documents(&midge, 4, &controls)
            .expect("rest");
        let end = cursor
            .next_typed_documents(&midge, 1, &controls)
            .expect("EOF");

        // Assert
        assert_eq!(pending.as_deref(), Some("b"));
        assert_eq!((first.len(), rest.len(), end.len()), (1, 3, 0));
        for (row, (id, value)) in first.iter().chain(&rest).zip([
            ("a", "earlier"),
            ("b", "updated"),
            ("d", "later"),
            ("z", "last"),
        ]) {
            assert_eq!(row.id(), id);
            assert_eq!(row.document().payload, serde_json::json!({"label":value}));
        }
        drop((cursor, first, rest));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    /// Refs #1867
    #[test]
    fn should_preserve_the_staged_overlay_across_the_full_typed_page_boundary() {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let midge = typed_table();
        midge
            .put_documents(
                TABLE,
                (0..=256)
                    .map(|i| {
                        (
                            Some(format!("{i:04}")),
                            serde_json::json!({"label": "persisted"}),
                        )
                    })
                    .collect(),
            )
            .expect("persisted rows");
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        let session = CassieSession::new("postgres".to_owned(), None);
        session.begin_transaction(None).expect("transaction");
        session
            .stage_document_write(
                TABLE,
                "0254-a".to_owned(),
                &serde_json::json!({"label": "inserted"}),
            )
            .expect("stage insert");
        session
            .stage_document_delete(TABLE, "0255".to_owned())
            .expect("stage delete");
        session
            .stage_document_write(
                TABLE,
                "0256".to_owned(),
                &serde_json::json!({"label": "updated"}),
            )
            .expect("stage update");
        let mut cursor = typed_cursor(&midge, Some(&session), &controls);

        // Act
        let page = cursor
            .next_typed_documents(&midge, 256, &controls)
            .expect("full page");
        session
            .stage_document_delete(TABLE, "0256".to_owned())
            .expect("later delete");
        let next = cursor
            .next_typed_documents(&midge, 256, &controls)
            .expect("short page");
        let end = cursor
            .next_typed_documents(&midge, 256, &controls)
            .expect("EOF");

        // Assert
        let expected = (0..=254)
            .map(|i| format!("{i:04}"))
            .chain(std::iter::once("0254-a".to_owned()))
            .collect::<Vec<_>>();
        assert_eq!(
            page.iter().map(AccountedDocument::id).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(page[255].document().payload["label"], "inserted");
        assert_eq!(
            next.iter().map(AccountedDocument::id).collect::<Vec<_>>(),
            ["0256"]
        );
        assert_eq!(next[0].document().payload["label"], "updated");
        assert!(end.is_empty());
        drop((cursor, page, next, end));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_consume_a_pending_session_row_before_a_direct_typed_batch() {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let midge = typed_fixture();
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        let mut cursor = typed_cursor(&midge, None, &controls);
        cursor.persisted_pending = cursor
            .persisted
            .next_accounted_document(&midge, &controls.storage_request())
            .expect("lookahead");
        let before = midge.query_scan_entries_for_diagnostics();

        // Act
        let first = cursor
            .next_typed_documents(&midge, 1, &controls)
            .expect("pending");
        let visits = midge.query_scan_entries_for_diagnostics() - before;
        let tail = cursor
            .next_typed_documents(&midge, 2, &controls)
            .expect("remaining");

        // Assert
        assert_eq!(first[0].id(), "b");
        assert_eq!(visits, 0);
        assert_eq!([tail[0].id(), tail[1].id()], ["c", "z"]);
        drop((cursor, first, tail));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_leave_zero_typed_demand_untouched_even_after_cancellation() {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let midge = typed_fixture();
        let handle = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits::default(),
            Instant::now(),
            handle.clone(),
        );
        let mut cursor = typed_cursor(&midge, None, &controls);
        let before = midge.query_scan_entries_for_diagnostics();
        handle.cancel();

        // Act
        let empty = cursor
            .next_typed_documents(&midge, 0, &controls)
            .expect("no-op");
        let positive = cursor.next_typed_documents(&midge, 1, &controls);

        // Assert
        assert_eq!(empty.len(), 0);
        assert!(matches!(positive, Err(CassieError::QueryCanceled)));
        assert_eq!(midge.query_scan_entries_for_diagnostics(), before);
        drop(cursor);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_return_session_cursor_pages_without_unaccounted_spare_document_slots() {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let path = std::env::temp_dir().join(format!(
            "cassie-session-cursor-page-capacity-{}",
            uuid::Uuid::new_v4()
        ));
        let midge = Midge::new_strict_with_data_dir(&path).expect("local Midge");
        midge.ensure_families_ready().expect("storage families");
        let collection = "session_cursor_page_capacity";
        midge
            .create_collection(collection, Schema { fields: Vec::new() })
            .expect("RowStore collection");
        for id in ["one", "two"] {
            midge
                .put_document(collection, Some(id.to_owned()), serde_json::json!({}))
                .expect("identity-only row");
        }
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let persisted = midge
            .open_row_cursor(collection, RowDecode::Full)
            .expect("open persisted cursor")
            .expect("RowStore cursor");
        let mut cursor =
            SessionRowCursor::new(None, collection, persisted, RowDecode::Full, &controls)
                .expect("session cursor");

        // Act
        let first = cursor
            .next_accounted_documents(&midge, 1, &controls)
            .expect("first one-row page");
        let second = cursor
            .next_accounted_documents(&midge, 1, &controls)
            .expect("second one-row page");
        drop(cursor);

        // Assert
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].id(), "one");
        assert_eq!(second[0].id(), "two");
        let document_bytes = first[0].accounted_bytes() + second[0].accounted_bytes();
        assert_eq!(controls.current_query_memory_bytes(), document_bytes);
        assert_eq!(
            first.capacity(),
            first.len(),
            "the returned Vec has only its retained document slots reserved"
        );
        assert_eq!(second.capacity(), second.len());
        drop(first);
        drop(second);
        assert_eq!(controls.current_query_memory_bytes(), 0);
        drop(midge);
        std::fs::remove_dir_all(path).expect("remove storage fixture");
    }

    #[test]
    fn should_reserve_sparse_staged_json_before_cloning_a_cursor_document() {
        // Arrange
        let mut nested = serde_json::Value::Null;
        for _ in 0..32 {
            nested = serde_json::json!({"a": nested});
        }
        let payload = super::PackedDocument::pack(&serde_json::json!({"payload": nested}))
            .expect("packed payload");
        let limits = CassieRuntimeLimits {
            query_memory_budget_bytes: 16 * 1_024,
            ..CassieRuntimeLimits::default()
        };
        let projections = [
            StagedProjection::Full,
            StagedProjection::Fields(vec!["payload".to_owned()]),
        ];

        for projection in &projections {
            let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
            let clone_calls = Cell::new(0);
            let retained_bytes = staged_document_retained_bytes("one", &payload, projection)
                .expect("staged document retained estimate");

            // Act
            let result =
                AccountedDocument::try_build(&controls.storage_request(), retained_bytes, || {
                    clone_calls.set(clone_calls.get() + 1);
                    let payload = match projection {
                        StagedProjection::Full => payload.unpack().into_owned(),
                        StagedProjection::Fields(fields) => {
                            super::project_payload_fields(&payload.unpack(), fields)
                        }
                    };
                    Ok(DocumentRef {
                        id: "one".to_owned(),
                        payload,
                    })
                })
                .map_err(CassieError::from);

            // Assert
            assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
            assert_eq!(clone_calls.get(), 0, "reserve before the staged clone");
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

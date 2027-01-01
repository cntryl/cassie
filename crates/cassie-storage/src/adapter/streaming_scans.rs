use super::{
    key_encoding, CassieError, DocumentRef, HashSet, Midge, OrderedRowScanRequest, Query, RowDecode,
};
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};
use crate::row_blob::RowSchema;
use cassie_core::request::accounted::retained::{add, grown_capacity, mul};
use cassie_core::request::accounted::Accounted;

mod accounted_page;
mod cached_lanes;
mod column_store;
mod id_lanes;
mod lane_proof;
mod named_rows;
mod projection;
#[cfg(test)]
mod tests;
mod typed_lanes;
mod vector_rows;

pub(super) use accounted_page::decode_expansion_factor;
use accounted_page::provisional_document_bytes;
pub(crate) use accounted_page::provisional_document_bytes as provisional_controlled_document_bytes;
pub(crate) use accounted_page::{provisional_page_bytes, ProvisionalTerms};
pub use accounted_page::{AccountedDocument, AccountedDocumentPage};
pub(crate) use lane_proof::LaneProof;
pub use lane_proof::ProvenValue;
pub use named_rows::NamedRows;
pub use typed_lanes::LanePage;

const STORAGE_SCAN_PAGE_ENTRIES: usize = super::scan_read_ahead::PAGE_ENTRIES;

impl Midge {
    /// The row-authoritative descriptor of a relation in the installed statement
    /// snapshot, when both use the same published storage identity.
    ///
    /// # Errors
    /// Returns an error if persisted relation metadata cannot be read.
    pub fn statement_row_store_schema(
        &self,
        collection: &str,
    ) -> Result<Option<crate::row_blob::RowSchema>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let database = self.relation_database(&collection);
        let Some(tx) = self.statement_data_read(&database) else {
            return Ok(None);
        };
        if tx.uses_current_descriptors() {
            return Ok(None);
        }
        let Some(relation) = Self::load_collection_metadata_from_tx(&tx, &collection)? else {
            return Ok(None);
        };
        if !relation.has_supported_storage_version()
            || relation.storage_mode.uses_column_store_storage()
            || relation.storage_id == 0
        {
            return Ok(None);
        }
        Ok(Self::load_row_schema_from_tx(&tx, &collection)?
            .filter(|schema| schema.relation_id == relation.storage_id))
    }

    /// Fetch selected fields of a candidate by the same row key and snapshot as
    /// the streaming row scan. The descriptor comes from the statement view.
    ///
    /// # Errors
    /// Returns an error if the statement view is absent or the row cannot be
    /// read, decoded or admitted.
    pub fn get_statement_projected_row(
        &self,
        collection: &str,
        row_schema: &crate::row_blob::RowSchema,
        projection: &HashSet<String>,
        id: &str,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<AccountedDocument>, CassieError> {
        check_controls(controls)?;
        let database = self.relation_database(collection);
        let tx = self.statement_data_read(&database).ok_or_else(|| {
            CassieError::Execution("projected point read lost its statement view".to_owned())
        })?;
        let key = Self::row_key(row_schema.relation_id, id);
        let raw = tx.get(&key).map_err(CassieError::from)?;
        self.record_query_scan_entry();
        if super::should_cancel_controlled_query_scan(controls) {
            return Err(CassieError::QueryCanceled);
        }
        check_controls(controls)?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let bytes =
            provisional_document_bytes(row_schema, Some(projection), false, key.len(), &raw[..])?;
        AccountedDocument::try_build_fresh_decode_optional(controls, bytes, || {
            let payload = super::decode_projected_row_with_hooks(
                row_schema,
                &raw,
                projection,
                tx.value_hooks(),
            )?;
            check_controls(controls)?;
            Ok(Some(DocumentRef {
                id: id.to_owned(),
                payload,
            }))
        })
    }
}

/// Which rows of the source the caller consumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowTraversal<'a> {
    CompleteSource,
    /// The caller may stop at visited rows.
    VisitedRows,
    /// No other row can matter to the caller, which checks each one it gets. A
    /// source that has no rows to read by their ids may return all of them.
    Named(&'a std::sync::Arc<NamedRows>),
}

impl RowTraversal<'_> {
    #[must_use]
    pub fn from_limit(limit: Option<usize>) -> Self {
        if limit.is_some() {
            Self::VisitedRows
        } else {
            Self::CompleteSource
        }
    }

    /// The same traversal for a source of several tables, where the ids of one
    /// table's rows mean nothing.
    #[must_use]
    pub const fn unnamed(self) -> RowTraversal<'static> {
        match self {
            Self::VisitedRows => RowTraversal::VisitedRows,
            Self::CompleteSource | Self::Named(_) => RowTraversal::CompleteSource,
        }
    }
}

/// Row authority has no column validation state. Column traversal either
/// requires complete ownership validation or intentionally visits rows only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorStorage {
    Row,
    ColumnCompletePending,
    ColumnCompleteValidated,
    ColumnVisited,
}

#[derive(Clone, Copy)]
enum PageRead {
    Ordinary,
    Typed,
}

impl CursorStorage {
    fn new(column_store: bool, traversal: RowTraversal<'_>) -> Self {
        match (column_store, traversal) {
            (false, _) => Self::Row,
            (true, RowTraversal::VisitedRows) => Self::ColumnVisited,
            (true, RowTraversal::CompleteSource | RowTraversal::Named(_)) => {
                Self::ColumnCompletePending
            }
        }
    }
}

pub struct MidgeRowCursor {
    tx: crate::adapter::DataReadTransaction,
    prefix: Vec<u8>,
    last_key: Option<Vec<u8>>,
    /// The next page starts at `last_key` itself rather than after it: the
    /// key of an unconsumed row the lane reader stopped before.
    resume_at_last_key: bool,
    row_schema: crate::row_blob::RowSchema,
    projection: Option<HashSet<String>>,
    column_fields: super::ColumnFieldSelection,
    include_historical_aliases: bool,
    exhausted: bool,
    pending: Option<AccountedDocument>,
    ahead: super::scan_read_ahead::ReadAhead,
    last_key_memory: Option<QueryMemoryReservation>,
    storage: CursorStorage,
    collection: String,
    pruning: Option<super::ColumnPruning>,
    /// The integer lane proof, resolved once: schema and projection are fixed.
    lane_selection: lane_proof::LaneSelection,
    /// The heap payload decode and its charge, planned once for the same reason.
    decode_plan: crate::row_blob::RowDecodePlan,
    decode_terms: Option<ProvisionalTerms>,
    lane_cache: cached_lanes::LaneCacheState,
    /// The only rows to return, when the caller has named them.
    named: Option<named_rows::NamedRead>,
}

impl std::fmt::Debug for MidgeRowCursor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MidgeRowCursor")
            .field("prefix", &self.prefix)
            .field("last_key", &self.last_key)
            .field("resume_at_last_key", &self.resume_at_last_key)
            .field("exhausted", &self.exhausted)
            .field("storage", &self.storage)
            .field("has_pending", &self.pending.is_some())
            .field("named", &self.named)
            .finish_non_exhaustive()
    }
}

impl MidgeRowCursor {
    /// The access path actually installed on this cursor.
    #[doc(hidden)]
    #[must_use]
    pub const fn source_read_kind(&self) -> cassie_runtime::controls::SourceReadKind {
        use cassie_runtime::controls::SourceReadKind;
        match self.storage {
            CursorStorage::Row if self.named.is_some() => SourceReadKind::NamedHeap,
            CursorStorage::Row => SourceReadKind::HeapScan,
            _ => SourceReadKind::ColumnScan,
        }
    }

    /// Lets a column-table scan skip whole segments that a conjunctive filter
    /// excludes. Skipping is purely an optimization: only verified summaries
    /// skip, and every other segment is read as usual.
    pub fn set_column_pruning(&mut self, midge: &Midge, filter: &super::ColumnBatchScanFilter) {
        if self.storage == CursorStorage::Row || !midge.column_pruning_enabled() {
            return;
        }
        self.pruning = super::ColumnPruning::resolve(&self.collection, &self.row_schema, filter);
    }

    ///
    /// # Errors
    /// Returns an error if the next document cannot be read, decoded, or admitted.
    pub fn next_accounted_document(
        &mut self,
        midge: &Midge,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<AccountedDocument>, CassieError> {
        let mut documents =
            self.next_accounted_documents(midge, 1, controls, PageRead::Ordinary)?;
        Ok(documents.pop())
    }

    /// Reads up to `limit` rows, sharing storage scans between them.
    ///
    /// # Errors
    /// Returns an error if the requested documents cannot be read, decoded, or admitted.
    pub fn next_accounted_rows(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<AccountedDocument>, CassieError> {
        self.next_accounted_documents(midge, limit, controls, PageRead::Ordinary)
    }

    ///
    /// # Errors
    /// Returns an error if the requested documents cannot be read or decoded.
    pub fn next_documents(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<DocumentRef>, CassieError> {
        let page = self.next_accounted_documents(midge, limit, controls, PageRead::Ordinary)?;
        Ok(page
            .into_iter()
            .map(AccountedDocument::into_unaccounted_document)
            .collect())
    }

    ///
    /// # Errors
    /// Returns an error if page reading or request memory admission fails.
    pub fn next_accounted_page(
        &mut self,
        midge: &Midge,
        max_rows: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<AccountedDocumentPage, CassieError> {
        check_controls(controls)?;
        let fetch_rows = max_rows.saturating_add(1);
        let mut documents =
            self.next_accounted_documents(midge, fetch_rows, controls, PageRead::Ordinary)?;
        let has_more = documents.len() > max_rows;
        if has_more {
            self.pending = documents.pop();
        }
        Ok(AccountedDocumentPage::from_documents(documents, has_more))
    }

    /// Reads only the requested typed input, without a lookahead. Declines
    /// without advancing when the regular cursor must handle pending state.
    ///
    /// # Errors
    /// Propagates storage, decoding, interruption and admission failures.
    #[doc(hidden)]
    pub fn try_next_typed_documents(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Option<Vec<AccountedDocument>>, CassieError> {
        if self.storage != CursorStorage::Row || self.pending.is_some() {
            return Ok(None);
        }
        self.next_accounted_documents(midge, limit, controls, PageRead::Typed)
            .map(Some)
    }

    fn next_accounted_documents(
        &mut self,
        midge: &Midge,
        limit: usize,
        controls: &StorageRequestContext<'_>,
        read: PageRead,
    ) -> Result<Vec<AccountedDocument>, CassieError> {
        check_controls(controls)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.leave_lane_cache()?;

        if self.storage == CursorStorage::ColumnCompletePending {
            midge.validate_selected_column_store_field_markers(
                &self.tx,
                &self.collection,
                &self.row_schema,
                &self.column_fields,
                || check_controls(controls),
            )?;
            self.storage = CursorStorage::ColumnCompleteValidated;
        }
        let mut documents = Vec::new();
        if let Some(pending) = self.pending.take() {
            push_accounted_document(&mut documents, pending)?;
        }
        while !self.exhausted && documents.len() < limit {
            if self.named.is_some() {
                self.read_named_documents(midge, limit, controls, &mut documents, read)?;
            } else {
                self.read_storage_page(midge, limit, controls, &mut documents, read)?;
            }
        }
        // The budget counts documents, so a page keeps no slots to spare.
        documents.shrink_to_fit();
        Ok(documents)
    }

    fn read_storage_page(
        &mut self,
        midge: &Midge,
        result_limit: usize,
        controls: &StorageRequestContext<'_>,
        documents: &mut Vec<AccountedDocument>,
        read: PageRead,
    ) -> Result<(), CassieError> {
        check_controls(controls)?;
        let remaining = result_limit.saturating_sub(documents.len());
        // A page comes from the entries read ahead or else from one new scan.
        let mut ahead = std::mem::take(&mut self.ahead);
        let mut storage_limit = 0;
        let mut opened = None;
        if ahead.is_empty() {
            storage_limit = ahead.page_entries(remaining);
            let (mut query_key_memory, query) =
                self.query_for_next_page(controls, storage_limit)?;
            midge.record_query_scan_opened();
            let scan = self.tx.scan(&query).map_err(CassieError::from)?;
            // Midge owns its start bound but shares the query's prefix.
            // Retain that charge until the iterator drops.
            drop(query);
            query_key_memory.shrink_to(self.prefix.len());
            opened = Some((scan, query_key_memory));
        }
        let mut scanned_entries = 0usize;
        // The schema, projection and alias mode stay fixed for this page.
        let integers = projection::PageIntegers::default();

        while documents.len() < result_limit {
            check_controls_at(controls, scanned_entries)?;
            let entry = match opened.as_mut() {
                Some((scan, _)) => scan.next().transpose().map_err(CassieError::from)?,
                None => ahead.pop(),
            };
            let Some((raw_key, raw_value)) = entry else {
                if opened.is_some() && scanned_entries < storage_limit {
                    self.exhausted = true;
                }
                break;
            };
            scanned_entries = scanned_entries.saturating_add(1);
            if let Some(pruning) = self.pruning.as_mut() {
                if let Some(last_skipped) = pruning.skip_to(midge, &self.tx, &raw_key, controls)? {
                    let memory = controls.reserve_query_memory(last_skipped.len())?;
                    self.last_key = Some(last_skipped);
                    self.last_key_memory = Some(memory);
                    self.resume_at_last_key = false;
                    ahead.discard();
                    opened = None;
                    break;
                }
            }
            midge.record_query_scan_entry();
            if super::should_cancel_controlled_query_scan(controls) {
                return Err(CassieError::QueryCanceled);
            }

            let next_key_memory = controls.reserve_query_memory(raw_key.len())?;
            self.last_key = Some(raw_key.to_vec());
            self.last_key_memory = Some(next_key_memory);
            self.resume_at_last_key = false;

            if self.storage != CursorStorage::Row {
                if let Some(document) =
                    self.decode_column_store_document(midge, &raw_key, &raw_value, controls)?
                {
                    push_accounted_document(documents, document)?;
                }
                continue;
            }

            let retained_bytes = accounted_page::provisional_page_bytes(
                &mut self.decode_terms,
                &self.row_schema,
                self.projection.as_ref(),
                self.include_historical_aliases,
                raw_key.len(),
                &raw_value[..],
            )?;
            let Some(document) = AccountedDocument::try_build_fresh_decode_optional(
                controls,
                retained_bytes,
                || self.decode_heap_row(&raw_key, &raw_value, read, &integers),
            )?
            else {
                continue;
            };
            push_accounted_document(documents, document)?;
        }
        if let Some((scan, _)) = opened.as_mut().filter(|_| !self.exhausted) {
            ahead.fill(
                scan,
                storage_limit.saturating_sub(scanned_entries),
                controls,
            );
        }
        self.exhausted |= ahead.is_empty() && ahead.ends_range();
        self.ahead = ahead;
        Ok(())
    }

    /// Decodes one heap row, or nothing for a key that names no document.
    fn decode_heap_row(
        &self,
        raw_key: &[u8],
        raw_value: &[u8],
        read: PageRead,
        integers: &projection::PageIntegers,
    ) -> Result<Option<DocumentRef>, CassieError> {
        let Some(id) = key_encoding::utf8_suffix_after_prefix(raw_key, &self.prefix)
            .filter(|id| !id.is_empty())
        else {
            return Ok(None);
        };
        if let (PageRead::Typed, Some(fields)) = (read, self.projection.as_ref()) {
            if let Some(payload) = integers.decode(&self.row_schema, fields, raw_value) {
                return Ok(Some(DocumentRef { id, payload }));
            }
        }
        let payload = self.decode_heap_payload(raw_value)?;
        Ok(Some(DocumentRef { id, payload }))
    }

    fn decode_heap_payload(&self, raw_value: &[u8]) -> Result<serde_json::Value, CassieError> {
        self.decode_plan
            .decode(raw_value, &self.tx.value_hooks().decode_json)
            .map_err(Into::into)
    }

    fn query_for_next_page(
        &self,
        controls: &StorageRequestContext<'_>,
        storage_limit: usize,
    ) -> Result<(QueryMemoryReservation, Query), CassieError> {
        let query_key_bytes = self.prefix.len().saturating_add(
            self.last_key
                .as_ref()
                .map_or(0, |key| key.len().saturating_add(1)),
        );
        let memory = controls.reserve_query_memory(query_key_bytes)?;
        let mut query = Query::new()
            .prefix(self.prefix.clone().into())
            .limit(storage_limit);
        if let Some(last_key) = self.last_key.as_ref() {
            let mut next_key = Vec::with_capacity(last_key.len() + 1);
            next_key.extend_from_slice(last_key);
            if !self.resume_at_last_key {
                next_key.push(0);
            }
            query = query.start_key(next_key.into());
        }
        Ok((memory, query))
    }

    /// The next page starts after `key`, the last row consumed.
    fn remember_last_key(&mut self, key: Vec<u8>, memory: QueryMemoryReservation) {
        self.last_key = Some(key);
        self.last_key_memory = Some(memory);
        self.resume_at_last_key = false;
    }

    /// The next page starts at `key`, a row left unconsumed.
    fn resume_at(&mut self, key: Vec<u8>, memory: QueryMemoryReservation) {
        self.last_key = Some(key);
        self.last_key_memory = Some(memory);
        self.resume_at_last_key = true;
    }
}

fn push_accounted_document(
    documents: &mut Vec<AccountedDocument>,
    document: AccountedDocument,
) -> Result<(), CassieError> {
    documents.try_reserve(1).map_err(|error| {
        CassieError::ResourceLimit(format!("unable to retain controlled storage page: {error}"))
    })?;
    documents.push(document);
    Ok(())
}

fn check_controls(controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

/// Cancellation on every entry of a scan, and the deadline when it is due.
fn check_controls_at(
    controls: &StorageRequestContext<'_>,
    entry: usize,
) -> Result<(), CassieError> {
    if controls.is_canceled() || cassie_runtime::request::deadline_due(entry, false) {
        check_controls(controls)
    } else {
        Ok(())
    }
}

impl Midge {
    ///
    /// # Errors
    /// Returns an error if the collection schema or native read transaction cannot be opened.
    pub fn open_row_cursor(
        &self,
        collection: &str,
        decode: RowDecode,
    ) -> Result<Option<MidgeRowCursor>, CassieError> {
        self.open_row_cursor_with_traversal(collection, decode, RowTraversal::CompleteSource)
    }

    ///
    /// # Errors
    /// Returns an error if the collection schema or native read transaction cannot be opened.
    pub fn open_row_cursor_with_traversal(
        &self,
        collection: &str,
        decode: RowDecode,
        traversal: RowTraversal<'_>,
    ) -> Result<Option<MidgeRowCursor>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let column_store = self.collection_uses_column_store(&collection)?;
        let row_schema = self.row_schema(&collection)?;
        self.open_row_cursor_with_schema(collection, row_schema, column_store, decode, traversal)
            .map(Some)
    }

    fn open_row_cursor_with_schema(
        &self,
        collection: String,
        row_schema: RowSchema,
        column_store: bool,
        decode: RowDecode,
        traversal: RowTraversal<'_>,
    ) -> Result<MidgeRowCursor, CassieError> {
        let prefix = if column_store {
            Self::column_store_row_prefix(row_schema.relation_id)
        } else {
            Self::row_prefix(row_schema.relation_id)
        };
        let (projection, include_historical_aliases) = decode.into_projection();
        let column_fields = if column_store {
            super::ColumnFieldSelection::new(&row_schema, projection.as_ref())
        } else {
            super::ColumnFieldSelection::default()
        };
        // Aliases only widen a projected decode; a complete decode reads active fields.
        let decode_plan = crate::row_blob::RowDecodePlan::new(
            &row_schema,
            projection.as_ref(),
            projection.is_some() && include_historical_aliases,
        );
        Ok(MidgeRowCursor {
            tx: self.begin_data_readonly_tx_for(&collection)?,
            prefix,
            last_key: None,
            resume_at_last_key: false,
            row_schema,
            projection,
            column_fields,
            include_historical_aliases,
            exhausted: false,
            pending: None,
            ahead: super::scan_read_ahead::ReadAhead::default(),
            last_key_memory: None,
            storage: CursorStorage::new(column_store, traversal),
            collection,
            pruning: None,
            lane_selection: lane_proof::LaneSelection::Unresolved,
            decode_plan,
            decode_terms: None,
            lane_cache: cached_lanes::LaneCacheState::default(),
            named: None,
        })
    }

    pub(super) fn scan_complete_rows_with_schema<F>(
        &self,
        collection: &str,
        schema: Accounted<RowSchema>,
        column_store: bool,
        controls: &StorageRequestContext<'_>,
        visit: F,
    ) -> Result<usize, CassieError>
    where
        F: FnMut(DocumentRef) -> Result<bool, CassieError>,
    {
        check_controls(controls)?;
        if column_store {
            let directory = mul(
                grown_capacity(schema.get().fields.len(), 4)?,
                std::mem::size_of::<usize>(),
            )?;
            let _cursor_memory = controls.reserve_query_memory(add(
                add(collection.len(), directory)?,
                std::mem::size_of::<MidgeRowCursor>() + 32,
            )?)?;
            let (row_schema, _schema_memory) = schema.into_parts();
            let mut cursor = self.open_row_cursor_with_schema(
                collection.to_owned(),
                row_schema,
                true,
                RowDecode::Full,
                RowTraversal::CompleteSource,
            )?;
            return visit_rows(
                || cursor.next_accounted_document(self, controls),
                controls,
                visit,
            );
        }

        let mut cursor = self.open_controlled_ordered_row_cursor_with_schema(
            OrderedRowScanRequest {
                collection,
                decode: RowDecode::Full,
                start_bound: None,
                end_bound: None,
                reverse: false,
                limit: None,
            },
            schema,
            controls,
        )?;
        visit_rows(
            || cursor.next_accounted_document(self, controls),
            controls,
            visit,
        )
    }

    /// Callback scans may stop after any visited row. Full-input callers must
    /// opt into complete-source validation before their first callback.
    ///
    /// # Errors
    /// Returns the visitor error or a storage error from opening or advancing the scan.
    pub fn scan_rows_until<E, F>(
        &self,
        collection: &str,
        decode: RowDecode,
        controls: &StorageRequestContext<'_>,
        visit: F,
    ) -> Result<usize, E>
    where
        E: From<CassieError>,
        F: FnMut(DocumentRef) -> Result<bool, E>,
    {
        self.scan_rows_until_with_traversal(
            collection,
            decode,
            RowTraversal::VisitedRows,
            controls,
            visit,
        )
    }

    ///
    /// # Errors
    /// Returns the visitor error or a storage error from opening or advancing the scan.
    pub fn scan_rows_until_with_traversal<E, F>(
        &self,
        collection: &str,
        decode: RowDecode,
        traversal: RowTraversal<'_>,
        controls: &StorageRequestContext<'_>,
        visit: F,
    ) -> Result<usize, E>
    where
        E: From<CassieError>,
        F: FnMut(DocumentRef) -> Result<bool, E>,
    {
        check_controls(controls).map_err(E::from)?;
        let collection = self.canonical_collection_name(collection);
        if self
            .collection_uses_column_store(&collection)
            .map_err(E::from)?
        {
            let mut cursor = self
                .open_row_cursor_with_traversal(&collection, decode, traversal)
                .map_err(E::from)?
                .ok_or_else(|| {
                    E::from(CassieError::Execution(
                        "controlled ColumnStore cursor unavailable".to_owned(),
                    ))
                })?;
            return visit_rows(
                || cursor.next_accounted_document(self, controls),
                controls,
                visit,
            );
        }

        let mut cursor = self
            .open_controlled_ordered_row_cursor(
                OrderedRowScanRequest {
                    collection: &collection,
                    decode,
                    start_bound: None,
                    end_bound: None,
                    reverse: false,
                    limit: None,
                },
                controls,
            )
            .map_err(E::from)?;
        visit_rows(
            || cursor.next_accounted_document(self, controls),
            controls,
            visit,
        )
    }
}

fn visit_rows<E, F>(
    mut next: impl FnMut() -> Result<Option<AccountedDocument>, CassieError>,
    controls: &StorageRequestContext<'_>,
    mut visit: F,
) -> Result<usize, E>
where
    E: From<CassieError>,
    F: FnMut(DocumentRef) -> Result<bool, E>,
{
    let mut emitted = 0;
    while let Some(accounted) = next().map_err(E::from)? {
        let (document, _document_memory) = accounted.into_parts();
        emitted += 1;
        let keep_scanning = visit(document)?;
        check_controls(controls).map_err(E::from)?;
        if !keep_scanning {
            break;
        }
    }
    check_controls(controls).map_err(E::from)?;
    Ok(emitted)
}

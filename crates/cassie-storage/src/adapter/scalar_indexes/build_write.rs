//! Writes of an index build, which wait for storage that cannot keep up.
//!
//! A build commits and flushes many times in a row, and so do the builds of
//! many small indexes at startup. Midge then refuses a write until it has
//! merged some of the files. It refuses before it applies anything, so the
//! same batch can be written again.

use super::{CassieError, Midge, RowDecode, SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE};
use crate::adapter::vector_indexes::retry_bulk_write_stall;
use crate::adapter::{
    AdapterTransaction, DocumentRef, NativePublicationControlScope, NativeRequestControls,
    QueryMemoryReservation, RowTraversal, StorageRequestContext,
};
use cassie_core::request::accounted::{json::retained_bytes, retained::add};
use cassie_core::request::{
    Interruption, RequestCancellation, RequestMemory, DEFAULT_QUERY_MEMORY_BUDGET_BYTES,
};
use std::mem::size_of;

impl Midge {
    /// Commits what `stage` adds to a transaction on the data of `collection`.
    /// `stage` runs again for each attempt.
    ///
    /// # Errors
    ///
    /// Returns the error of `stage`, or of a commit that no waiting helps.
    pub(in crate::adapter) fn commit_index_build_batch(
        &self,
        collection: &str,
        stage: impl Fn(&mut AdapterTransaction) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        retry_bulk_write_stall(|| {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            stage(&mut tx)?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })
    }

    /// Calls `visit` with the rows of `collection`, a bounded number at a time.
    /// The current request can stop it at each row.
    ///
    /// # Errors
    ///
    /// Returns the error of `visit`, or of the read.
    pub(in crate::adapter) fn visit_rows_for_build(
        &self,
        collection: &str,
        mut visit: impl FnMut(&[DocumentRef]) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let memory = RequestMemory::new(DEFAULT_QUERY_MEMORY_BUDGET_BYTES);
        let cancellation = RequestCancellation::new();
        let request = NativePublicationControlScope::current_request_controls();
        let current = request.as_ref().map(NativeRequestControls::context);
        let interruption = current.as_ref().map_or_else(
            || Interruption::new(None, &cancellation),
            StorageRequestContext::interruption,
        );
        let controls = StorageRequestContext::new(None, interruption, &memory);
        let mut rows = Vec::new();
        self.scan_rows_until_with_traversal(
            collection,
            RowDecode::Full,
            RowTraversal::CompleteSource,
            &controls,
            |row| {
                rows.push(row);
                if rows.len() == SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE {
                    visit(&rows)?;
                    rows.clear();
                }
                Ok::<_, CassieError>(true)
            },
        )?;
        if rows.is_empty() {
            return Ok(());
        }
        visit(&rows)
    }

    /// The controls of the current statement, so that a build or a check is
    /// charged to its memory budget. Work without a statement, such as recovery
    /// at startup, has no budget.
    pub(in crate::adapter) fn build_controls() -> StorageRequestContext<'static> {
        NativePublicationControlScope::current_request_controls().map_or_else(
            || {
                StorageRequestContext::new(
                    None,
                    Interruption::new(None, &RequestCancellation::new()),
                    &RequestMemory::new(usize::MAX),
                )
            },
            |request| request.context(),
        )
    }

    /// Calls `visit` with the rows of `collection` in the order of their ids.
    /// Only one decoded row is held, and the current statement pays for it.
    ///
    /// # Errors
    ///
    /// Returns the error of `visit`, or of the read.
    #[doc(hidden)]
    pub fn visit_table_rows<E: From<CassieError>>(
        &self,
        collection: &str,
        mut visit: impl FnMut(DocumentRef) -> Result<(), E>,
    ) -> Result<(), E> {
        self.scan_rows_until_with_traversal(
            collection,
            RowDecode::Full,
            RowTraversal::CompleteSource,
            &Self::build_controls(),
            |row| visit(row).map(|()| true),
        )
        .map(|_| ())
    }

    /// Every row of `collection` in the order of their ids, with the memory
    /// that the current statement pays for them.
    ///
    /// # Errors
    ///
    /// Returns an error when the rows cannot be read or do not fit the budget.
    pub(in crate::adapter) fn charged_table_rows(
        &self,
        collection: &str,
    ) -> Result<(Vec<DocumentRef>, QueryMemoryReservation), CassieError> {
        let mut memory = Self::build_controls().reserve_query_memory(0)?;
        let mut rows = Vec::new();
        self.visit_table_rows(collection, |row| {
            let payload = retained_bytes(&row.payload)?;
            memory.try_grow(add(
                payload,
                add(row.id.capacity(), 2 * size_of::<DocumentRef>())?,
            )?)?;
            rows.push(row);
            Ok::<_, CassieError>(())
        })?;
        Ok((rows, memory))
    }

    pub(in crate::adapter) fn flush_index_build(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        retry_bulk_write_stall(|| self.flush_data_family_for_collection(collection))
    }
}

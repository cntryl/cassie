//! How many rows one storage call reads, and the memory that covers them.

use cassie_core::request::RequestMemoryReservation;

use super::CassieError;
use crate::adapter::StorageRequestContext;

/// The most rows one storage call reads.
pub const DOCUMENT_BATCH_ROWS: usize = 128;
/// How many times more rows a storage call may read than the one before it.
const BATCH_GROWTH: usize = 8;
/// The stored bytes that one storage call may be expected to return.
const BATCH_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct ReadAhead {
    window: usize,
    /// Set when query memory did not admit a batch.
    one_at_a_time: bool,
    largest_row: usize,
    /// Covers the stored bytes of the rows read ahead.
    memory: Option<RequestMemoryReservation>,
}

impl ReadAhead {
    pub(super) const fn new() -> Self {
        Self {
            window: 1,
            one_at_a_time: false,
            largest_row: 0,
            memory: None,
        }
    }

    /// Whether the next of `queued` rows is read on its own.
    pub(super) const fn reads_single_rows(&self, queued: usize) -> bool {
        self.one_at_a_time || queued == 1 || (self.window == 1 && self.largest_row > 0)
    }

    /// The rows that the next storage call may read.
    pub(super) const fn window(&self) -> usize {
        self.window
    }

    /// Reads `rows` rows with `read`. Query memory covers the size expected
    /// from the largest row so far, and then the size of the rows. Returns no
    /// row when it does not admit the first, and one row when it does not admit
    /// the second; rows are read one at a time from then on.
    ///
    /// The window grows as far as [`BATCH_BYTES`] allows. Until a row was
    /// found, a call reads one row, to learn its size.
    pub(super) fn read<T>(
        &mut self,
        controls: Option<&StorageRequestContext<'_>>,
        rows: usize,
        size: impl Fn(&T) -> usize,
        read: impl FnOnce() -> Result<Vec<T>, CassieError>,
    ) -> Result<Vec<T>, CassieError> {
        let expected = rows.saturating_mul(self.largest_row);
        if !self.reserve(controls, expected) {
            return Ok(Vec::new());
        }
        let mut found = read()?;
        let bytes = found.iter().map(&size).sum();
        self.learn(found.iter().map(size).max().unwrap_or(0));
        if bytes <= expected {
            self.release(expected - bytes);
        } else if !self.reserve(controls, bytes) {
            found.truncate(1);
        }
        Ok(found)
    }

    /// Grows the window as far as rows of `bytes` bytes allow.
    pub(super) fn learn(&mut self, bytes: usize) {
        self.largest_row = self.largest_row.max(bytes);
        if let Some(fitting) = BATCH_BYTES.checked_div(self.largest_row) {
            self.window = (self.window * BATCH_GROWTH)
                .min(fitting)
                .clamp(1, DOCUMENT_BATCH_ROWS);
        }
    }

    /// Releases the charge of a row that is no longer held.
    pub(super) fn release(&mut self, bytes: usize) {
        if let Some(memory) = &mut self.memory {
            memory.shrink_to(memory.bytes() - bytes);
        }
    }

    fn reserve(&mut self, controls: Option<&StorageRequestContext<'_>>, bytes: usize) -> bool {
        self.memory = None;
        if let Some(controls) = controls {
            self.memory = controls.reserve_optional_query_memory(bytes);
            self.one_at_a_time |= self.memory.is_none();
        }
        !self.one_at_a_time
    }
}

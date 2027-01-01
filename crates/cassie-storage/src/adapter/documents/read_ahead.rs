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

/// A batch may use one part in this many of the query memory budget.
const BUDGET_SHARE: usize = 16;

#[cfg(test)]
thread_local! {
    /// Makes reads on this thread take one row each.
    pub(in crate::adapter) static SINGLE_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Reading ahead is optional, and the operator that consumes the rows needs the
/// budget more. A batch takes a small part of it, and none while more than half
/// is in use. This holds for the request and for the pools it draws on.
pub(in crate::adapter) struct ReadAhead {
    window: usize,
    largest_row: usize,
    /// Covers the stored bytes of the rows read ahead.
    memory: Option<RequestMemoryReservation>,
}

type Controls<'a, 'c> = Option<&'a StorageRequestContext<'c>>;

impl ReadAhead {
    pub(in crate::adapter) const fn new() -> Self {
        Self {
            window: 1,
            largest_row: 0,
            memory: None,
        }
    }

    /// Whether a stored row was found, so that its size is known.
    pub(in crate::adapter) const fn knows_row_size(&self) -> bool {
        self.largest_row > 0
    }

    /// How many of `queued` rows the next storage call may read. It is one
    /// until the size of a row is known.
    pub(in crate::adapter) fn rows(&self, controls: Controls<'_, '_>, queued: usize) -> usize {
        #[cfg(test)]
        if SINGLE_ROWS.get() {
            return 1;
        }
        let fitting = Self::room(controls)
            .checked_div(self.largest_row)
            .unwrap_or(1);
        self.window.min(fitting).min(queued).max(1)
    }

    /// Reads `rows` rows with `read`. Query memory covers the size expected
    /// from the largest row so far, and then the size of the rows. Returns no
    /// row when it does not admit the first. Rows that are larger than expected
    /// have to keep to the limits as well: otherwise one row is returned, which
    /// is not charged, like a row that is read on its own.
    pub(in crate::adapter) fn read<T>(
        &mut self,
        controls: Controls<'_, '_>,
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
        } else {
            self.memory = None;
            if bytes > Self::room(controls) || !self.reserve(controls, bytes) {
                found.truncate(1);
            }
        }
        Ok(found)
    }

    /// Lets the next call read more rows once a row of `bytes` bytes was found.
    pub(in crate::adapter) fn learn(&mut self, bytes: usize) {
        self.largest_row = self.largest_row.max(bytes);
        if self.knows_row_size() {
            self.window = (self.window * BATCH_GROWTH).min(DOCUMENT_BATCH_ROWS);
        }
    }

    /// Releases the charge of a row that is no longer held.
    pub(in crate::adapter) fn release(&mut self, bytes: usize) {
        if let Some(memory) = &mut self.memory {
            memory.shrink_to(memory.bytes() - bytes);
        }
    }

    /// The stored bytes that a batch may hold.
    fn room(controls: Controls<'_, '_>) -> usize {
        controls.map_or(BATCH_BYTES, |controls| {
            let room = controls.optional_query_memory_room(BUDGET_SHARE);
            room.unwrap_or(0).min(BATCH_BYTES)
        })
    }

    /// Whether the request came to need the memory of the rows read ahead. If
    /// so, it is released, and the caller has to drop those rows.
    pub(in crate::adapter) fn give_back(&mut self, controls: Controls<'_, '_>) -> bool {
        let gives_back = self
            .memory
            .as_ref()
            .is_some_and(|memory| memory.bytes() > 0)
            && controls.is_some_and(|controls| {
                controls.optional_query_memory_room(BUDGET_SHARE).is_none()
            });
        if gives_back {
            self.memory = None;
        }
        gives_back
    }

    /// Whether the rows read ahead have to go so that the caller can reserve
    /// `bytes`. If so, their memory is released, and the caller has to drop them.
    pub(in crate::adapter) fn make_room(
        &mut self,
        controls: Controls<'_, '_>,
        bytes: usize,
    ) -> bool {
        let is_short = self
            .memory
            .as_ref()
            .is_some_and(|memory| memory.bytes() > 0)
            && controls
                .is_some_and(|controls| controls.reserve_optional_query_memory(bytes).is_none());
        if is_short {
            self.memory = None;
        }
        is_short
    }

    fn reserve(&mut self, controls: Controls<'_, '_>, bytes: usize) -> bool {
        self.memory = None;
        let Some(controls) = controls else {
            return true;
        };
        self.memory = controls.reserve_optional_query_memory(bytes);
        self.memory.is_some()
    }
}

//! Raw entries read past the row a cursor needs now.
//!
//! Opening a storage scan positions one source in the memtable and one in every
//! file whose key range overlaps, so its cost grows with the files that recent
//! writes to any table left behind. A cursor that hands out one row at a time
//! must not pay that for each row.

use std::collections::VecDeque;
use std::mem::size_of;

use bytes::Bytes;

use super::{QueryMemoryReservation, StorageRequestContext};

/// Entries one storage scan may return.
pub(super) const PAGE_ENTRIES: usize = 256;
/// Two entries tell a single-row range from a longer one with one scan.
const FIRST_PAGE_ENTRIES: usize = 2;
const PAGE_GROWTH: usize = 4;
/// As above on cloud storage, where each scan downloads a window of several
/// hundred KiB in front of it and drops what it has not read at its end.
const REMOTE_PAGE_ENTRIES: usize = 16 * 1024;
/// Wide rows end a page early instead of being held in bulk.
pub(super) const MAX_BYTES: usize = 64 * 1024;
const REMOTE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// The part of a small query budget that may hold entries read ahead.
const BUDGET_SHARE: usize = 16;

pub(super) type RawEntry = (Bytes, Bytes);

/// Entries stay undecoded until the cursor reaches them, so a damaged row is
/// reported only when it is asked for.
pub(super) struct ReadAhead {
    entries: VecDeque<RawEntry>,
    memory: Option<QueryMemoryReservation>,
    next_page: usize,
    most_entries: usize,
    most_bytes: usize,
    ends_range: bool,
}

impl Default for ReadAhead {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            memory: None,
            next_page: FIRST_PAGE_ENTRIES,
            most_entries: PAGE_ENTRIES,
            most_bytes: MAX_BYTES,
            ends_range: false,
        }
    }
}

impl ReadAhead {
    /// Reads as far ahead as the storage of the scans asks for.
    pub(super) fn for_storage(is_remote: bool) -> Self {
        if !is_remote {
            return Self::default();
        }
        Self {
            most_entries: REMOTE_PAGE_ENTRIES,
            most_bytes: REMOTE_MAX_BYTES,
            ..Self::default()
        }
    }

    /// The entry that [`Self::pop`] takes.
    pub(super) fn first(&self) -> Option<&RawEntry> {
        self.entries.front()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the range holds nothing after the buffered entries.
    pub(super) fn ends_range(&self) -> bool {
        self.ends_range
    }

    /// Takes the next entry and gives its bytes back. Decoding charges a row
    /// more than its stored bytes, so a caller that keeps every row peaks no
    /// higher than it would without entries read ahead.
    pub(super) fn pop(&mut self) -> Option<RawEntry> {
        let entry = self.entries.pop_front()?;
        if self.entries.is_empty() {
            self.memory = None;
        } else if let Some(memory) = self.memory.as_mut() {
            memory.shrink_to(memory.bytes().saturating_sub(entry_bytes(&entry)));
        }
        Some(entry)
    }

    /// Forgets the buffered entries when the cursor moves elsewhere.
    pub(super) fn discard(&mut self) {
        self.entries.clear();
        self.memory = None;
        self.ends_range = false;
    }

    /// Entries the next scan should return for a caller that wants `wanted` now.
    /// Pages grow, so a cursor dropped early has read little it did not use.
    pub(super) fn page_entries(&mut self, wanted: usize) -> usize {
        let page = wanted.max(self.next_page).clamp(1, self.most_entries);
        self.next_page = page.saturating_mul(PAGE_GROWTH).min(self.most_entries);
        page
    }

    /// Keeps up to `limit` further entries of an open scan. Reading ahead is
    /// optional: it stops at the memory it may use, and leaves a storage error
    /// for the scan that needs the entry.
    pub(super) fn fill<E>(
        &mut self,
        scan: &mut impl Iterator<Item = Result<RawEntry, E>>,
        limit: usize,
        controls: &StorageRequestContext<'_>,
    ) {
        // The operator consuming the rows needs the budget more than this does.
        let budget = controls.query_memory_budget_bytes();
        let room = (budget / 2)
            .saturating_sub(controls.current_query_memory_bytes())
            .min(budget / BUDGET_SHARE)
            .min(self.most_bytes);
        let mut bytes = 0usize;
        for _ in 0..limit {
            // The caller reports the interruption.
            if controls.is_canceled() || controls.is_timed_out() {
                break;
            }
            let entry = match scan.next() {
                Some(Ok(entry)) => entry,
                Some(Err(_)) => break,
                None => {
                    self.ends_range = true;
                    break;
                }
            };
            if entry_bytes(&entry) > room.saturating_sub(bytes) {
                break;
            }
            bytes += entry_bytes(&entry);
            self.entries.push_back(entry);
        }
        if self.entries.is_empty() {
            return;
        }
        match controls.reserve_query_memory(bytes) {
            Ok(memory) => self.memory = Some(memory),
            Err(_) => self.discard(),
        }
    }
}

fn entry_bytes((key, value): &RawEntry) -> usize {
    size_of::<RawEntry>()
        .saturating_add(key.len())
        .saturating_add(value.len())
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::{RawEntry, ReadAhead, PAGE_ENTRIES};
    use crate::adapter::request_test_support::TestRequest;

    fn entry(index: usize, value_bytes: usize) -> RawEntry {
        (
            Bytes::from(format!("{index:04}")),
            Bytes::from(vec![0; value_bytes]),
        )
    }

    fn scan(entries: usize, value_bytes: usize) -> impl Iterator<Item = Result<RawEntry, String>> {
        (0..entries).map(move |index| Ok(entry(index, value_bytes)))
    }

    fn keys(ahead: &mut ReadAhead) -> Vec<Bytes> {
        std::iter::from_fn(|| ahead.pop().map(|(key, _)| key)).collect()
    }

    #[test]
    fn should_grow_pages_from_two_entries_up_to_the_scan_limit() {
        // Arrange
        let mut ahead = ReadAhead::default();

        // Act
        let one_at_a_time = [(); 6].map(|()| ahead.page_entries(1));
        let demanded = ahead.page_entries(PAGE_ENTRIES + 1);

        // Assert
        assert_eq!(one_at_a_time, [2, 8, 32, 128, 256, 256]);
        assert_eq!(demanded, PAGE_ENTRIES);
    }

    #[test]
    fn should_charge_only_the_entries_still_buffered() {
        // Arrange
        let owner = TestRequest::default();
        let mut ahead = ReadAhead::default();

        // Act
        ahead.fill(&mut scan(3, 10), 8, &owner.context());
        let mut held = vec![owner.current_query_memory_bytes()];
        let taken: Vec<_> = std::iter::from_fn(|| {
            let (key, _) = ahead.pop()?;
            held.push(owner.current_query_memory_bytes());
            Some(key)
        })
        .collect();

        // Assert
        let each = size_of::<RawEntry>() + 14;
        assert_eq!(held, [3 * each, 2 * each, each, 0]);
        assert_eq!(taken, ["0000", "0001", "0002"]);
        assert!(ahead.ends_range());
    }

    #[test]
    fn should_stop_before_an_entry_the_request_has_no_room_for() {
        // Arrange
        let share = 2 * super::entry_bytes(&entry(0, 100));
        let owner = TestRequest::with_budget(super::BUDGET_SHARE * share);
        let busy = TestRequest::with_budget(super::BUDGET_SHARE * share);
        let request = busy.context();
        let _operator = request.reserve_query_memory(super::BUDGET_SHARE * share / 2);
        let mut ahead = ReadAhead::default();
        let mut declined = ReadAhead::default();

        // Act
        ahead.fill(&mut scan(9, 100), 8, &owner.context());
        declined.fill(&mut scan(9, 100), 8, &request);

        // Assert
        assert_eq!(owner.current_query_memory_bytes(), share);
        assert_eq!(keys(&mut ahead), ["0000", "0001"]);
        assert!(!ahead.ends_range());
        assert!(declined.is_empty(), "half the budget is in use already");
    }

    /// Refs #2763
    #[test]
    fn should_stop_reading_ahead_when_the_request_is_over() {
        // Arrange
        let mut late = TestRequest::default();
        late.deadline = Some(std::time::Instant::now());
        let canceled = TestRequest::default();
        canceled.cancel();

        // Act
        let read = [&late, &canceled].map(|owner| {
            let mut ahead = ReadAhead::for_storage(true);
            let mut entries = scan(9, 100);
            ahead.fill(&mut entries, 8, &owner.context());
            entries.count()
        });

        // Assert
        assert_eq!(read, [9, 9], "entries left in the scan");
    }

    #[test]
    fn should_leave_a_storage_error_to_the_scan_that_needs_the_entry() {
        // Arrange
        let owner = TestRequest::default();
        let mut ahead = ReadAhead::default();
        let damaged = Err("damaged block".to_owned());
        let mut damaged_scan = [Ok(entry(0, 1)), damaged, Ok(entry(2, 1))].into_iter();

        // Act
        ahead.fill(&mut damaged_scan, 8, &owner.context());

        // Assert
        assert_eq!(keys(&mut ahead), ["0000"]);
        assert!(!ahead.ends_range());
    }
}

use std::mem::size_of;

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::{grow_vec, try_reserve_vec};
use cassie_runtime::QueryResult;

pub(super) const MAX_CACHED_BYTES: usize = 64 * 1024;
const MIN_ROW_FRAME_BYTES: usize = 7;

/// Query-owned frames for one completed materialized page.
pub(super) struct MaterializedRows {
    bytes: Vec<u8>,
    row_ends: Vec<usize>,
    memory: QueryMemoryReservation,
}

impl MaterializedRows {
    pub(super) fn try_new(result: &QueryResult) -> Option<Self> {
        let rows = result.row_count();
        // Even a zero-column DataRow takes a tag, length, and column count.
        let max_rows = MAX_CACHED_BYTES / (MIN_ROW_FRAME_BYTES + size_of::<usize>());
        if !(2..=max_rows).contains(&rows) {
            return None;
        }
        let admission = QueryMemoryReservation::from_core(result.admission().try_sibling(0).ok()?);
        let (row_ends, memory) = try_reserve_vec(rows, &admission).ok()?;
        Some(Self {
            bytes: Vec::new(),
            row_ends,
            memory,
        })
    }

    pub(super) fn try_push(&mut self, frame: &[u8]) -> bool {
        let needed = self.bytes.len().saturating_add(frame.len());
        if needed > self.bytes.capacity() {
            // grow_vec reserves a power-of-two replacement while the current
            // byte buffer and the offset table still hold their admission.
            let remaining = MAX_CACHED_BYTES - self.memory.as_core().bytes();
            if needed
                .max(4)
                .checked_next_power_of_two()
                .is_none_or(|capacity| capacity > remaining)
                || grow_vec(&mut self.bytes, frame.len(), &mut self.memory).is_err()
            {
                return false;
            }
        }
        self.bytes.extend_from_slice(frame);
        self.row_ends.push(self.bytes.len());
        true
    }

    pub(super) fn frames(&self) -> impl Iterator<Item = &[u8]> {
        let mut start = 0;
        self.row_ends.iter().map(move |&end| {
            let frame = &self.bytes[start..end];
            start = end;
            frame
        })
    }
}

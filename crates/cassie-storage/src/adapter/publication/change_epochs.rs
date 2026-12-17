//! Which heap relations a database family's publications changed, and when.
//!
//! Every publication of a family runs inside the family's publication
//! mutex, so publications are totally ordered. Every publication advances the
//! family's epoch before its native commit and clears the in-flight mark
//! after; one that changes heap rows also records the epoch for each relation
//! it touches.
//!
//! A read snapshot opened while no publication was in flight, with the epoch
//! unchanged across the open, holds exactly the heap state at that epoch. Two
//! such snapshots see the same rows of a relation when the relation has not
//! changed after the older of their epochs. A family that ever issued a native
//! writable handle can change rows outside this order, so it reports no
//! epochs from then on.

use std::collections::HashMap;

use parking_lot::Mutex;

/// What one publication changes in a family's heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::adapter) enum HeapChange {
    /// The rows of one relation, by storage relation id.
    Relation(u64),
    /// Rows of any relation, such as a range delete.
    Family,
}

#[derive(Debug, Default)]
pub(in crate::adapter) struct ChangeEpochs {
    state: Mutex<State>,
    /// Decoded metadata of this family at its latest observed epoch.
    pub(in crate::adapter) metadata: crate::adapter::metadata_cache::MetadataCache,
}

#[derive(Debug, Default)]
struct State {
    /// The epoch of the latest publication.
    published: u64,
    in_flight: bool,
    /// The latest epoch at which any relation's rows may have changed
    /// without being attributed to it.
    family: u64,
    relations: HashMap<u64, u64>,
    native_writer: bool,
}

/// Clears the in-flight mark when its publication ends, however it ends.
#[must_use = "the publication is in flight until this guard drops"]
pub(in crate::adapter) struct InFlight<'a> {
    epochs: &'a ChangeEpochs,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.epochs.state.lock().in_flight = false;
    }
}

impl ChangeEpochs {
    /// Marks a publication of `changes` in flight at a new epoch. Called
    /// inside the family's publication mutex, before the native commit.
    pub(in crate::adapter) fn begin(
        &self,
        changes: impl IntoIterator<Item = HeapChange>,
    ) -> InFlight<'_> {
        let mut state = self.state.lock();
        state.published = state.published.saturating_add(1);
        state.in_flight = true;
        let epoch = state.published;
        for change in changes {
            match change {
                HeapChange::Relation(relation) => {
                    state.relations.insert(relation, epoch);
                }
                HeapChange::Family => state.family = epoch,
            }
        }
        InFlight { epochs: self }
    }

    /// Opens a read snapshot with `open`, returning it with the epoch whose
    /// heap state it holds, or `None` when that cannot be known.
    ///
    /// # Errors
    /// Returns `open`'s error.
    pub(in crate::adapter) fn observe<T, E>(
        &self,
        open: impl FnOnce() -> Result<T, E>,
    ) -> Result<(T, Option<u64>), E> {
        let before = {
            let state = self.state.lock();
            (!state.in_flight && !state.native_writer).then_some(state.published)
        };
        let opened = open()?;
        let after = self.state.lock().published;
        Ok((opened, before.filter(|epoch| *epoch == after)))
    }

    /// Whether `relation`'s heap rows are the same in every snapshot whose
    /// epoch is at least `epoch`.
    pub(in crate::adapter) fn unchanged_since(&self, relation: u64, epoch: u64) -> bool {
        let state = self.state.lock();
        !state.native_writer
            && state.family <= epoch
            && state
                .relations
                .get(&relation)
                .is_none_or(|changed| *changed <= epoch)
    }

    /// Stops reporting epochs: a native writable handle can change rows
    /// outside the publication order.
    pub(in crate::adapter) fn disable(&self) {
        self.state.lock().native_writer = true;
    }
}

#[cfg(test)]
#[path = "change_epochs_tests.rs"]
mod tests;

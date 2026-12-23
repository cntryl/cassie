//! Which heap relations a database family's publications changed, and when.
//!
//! Every publication of a family runs inside the family's publication
//! mutex, so publications are totally ordered. Every publication advances the
//! family's epoch before its native commit and clears the in-flight mark
//! after; one that changes heap rows also records the epoch for each relation
//! it touches.
//!
//! A read snapshot holds at least every publication that had finished when it
//! opened. Two snapshots see the same rows of a relation when the relation has
//! not changed after the older of those epochs, so a publication in flight
//! costs only the relations it touches. A snapshot opened while no publication
//! was in flight, with the epoch unchanged across the open, holds exactly the
//! family state at that epoch, metadata included. A family that ever issued a
//! native writable handle can change rows outside this order, so it reports no
//! epochs from then on. Storage another process may write reports none either.
//! Commits of this process keep their order there: Midge refuses a commit
//! once another process holds the writer lease, and never compares one with
//! what another process wrote.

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

/// Where a read snapshot sits in its family's publication order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::adapter) struct SnapshotEpoch {
    /// The latest publication that had finished before the snapshot opened.
    finished: u64,
    /// No publication ran while the snapshot opened.
    quiet: bool,
}

impl SnapshotEpoch {
    /// The snapshot holds every publication up to this epoch, and may hold
    /// later ones.
    pub(in crate::adapter) const fn at_least(self) -> u64 {
        self.finished
    }

    /// The epoch whose family state the snapshot holds exactly, when known.
    pub(in crate::adapter) const fn exact(self) -> Option<u64> {
        if self.quiet {
            Some(self.finished)
        } else {
            None
        }
    }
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
    shared_writers: bool,
}

impl State {
    /// Every change to this family's rows is in the publication order.
    const fn is_complete(&self) -> bool {
        !self.native_writer && !self.shared_writers
    }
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

    /// Opens a read snapshot with `open`, returning it with its place in the
    /// publication order, or `None` once a native writer broke that order.
    ///
    /// # Errors
    /// Returns `open`'s error.
    pub(in crate::adapter) fn observe<T, E>(
        &self,
        open: impl FnOnce() -> Result<T, E>,
    ) -> Result<(T, Option<SnapshotEpoch>), E> {
        self.place(State::is_complete, open)
    }

    /// Opens a write transaction with `open`, returning it with its place in
    /// the order of this process's commits, or `None` once a native writer
    /// broke that order.
    ///
    /// # Errors
    /// Returns `open`'s error.
    pub(in crate::adapter) fn observe_write<T, E>(
        &self,
        open: impl FnOnce() -> Result<T, E>,
    ) -> Result<(T, Option<SnapshotEpoch>), E> {
        self.place(|state| !state.native_writer, open)
    }

    fn place<T, E>(
        &self,
        is_ordered: impl FnOnce(&State) -> bool,
        open: impl FnOnce() -> Result<T, E>,
    ) -> Result<(T, Option<SnapshotEpoch>), E> {
        let (published, in_flight, ordered) = {
            let state = self.state.lock();
            (state.published, state.in_flight, is_ordered(&state))
        };
        let opened = open()?;
        let quiet = !in_flight && self.state.lock().published == published;
        let epoch = SnapshotEpoch {
            finished: published - u64::from(in_flight),
            quiet,
        };
        Ok((opened, ordered.then_some(epoch)))
    }

    /// Whether `relation`'s heap rows are the same in every snapshot whose
    /// epoch is at least `epoch`.
    pub(in crate::adapter) fn unchanged_since(&self, relation: u64, epoch: u64) -> bool {
        let state = self.state.lock();
        state.is_complete()
            && state.family <= epoch
            && state
                .relations
                .get(&relation)
                .is_none_or(|changed| *changed <= epoch)
    }

    /// The epoch of the last change to any of `relations`, or `None` when a
    /// snapshot that holds at least `epoch` may miss it. Snapshots given the
    /// same answer for the same relations read the same rows from them.
    pub(in crate::adapter) fn last_change(&self, relations: &[u64], epoch: u64) -> Option<u64> {
        let state = self.state.lock();
        let last = relations
            .iter()
            .filter_map(|relation| state.relations.get(relation).copied())
            .fold(state.family, u64::max);
        (state.is_complete() && last <= epoch).then_some(last)
    }

    /// Whether the publication in flight is the first since `epoch`. Called
    /// between [`Self::begin`] and the native commit, inside the family's
    /// publication mutex, so no other one can start before that commit.
    pub(in crate::adapter) fn is_first_since(&self, epoch: u64) -> bool {
        let state = self.state.lock();
        !state.native_writer && state.published == epoch.saturating_add(1)
    }

    /// Stops reporting epochs: a native writable handle can change rows
    /// outside the publication order.
    pub(in crate::adapter) fn disable(&self) {
        self.state.lock().native_writer = true;
    }

    /// Stops reporting epochs to readers: another process may change rows.
    pub(in crate::adapter) fn admit_shared_writers(&self) {
        self.state.lock().shared_writers = true;
    }
}

#[cfg(test)]
#[path = "change_epochs_tests.rs"]
mod tests;

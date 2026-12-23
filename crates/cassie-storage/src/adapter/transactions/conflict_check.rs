//! Decides whether Midge has to check a commit's writes for conflicts.
//!
//! Midge checks each write against its files within a fixed 8 MiB and refuses
//! a larger commit, about 2,000 updated rows. Every commit of a database runs
//! inside its publication mutex, so when none finished since a transaction
//! began, no write can conflict with it and the check has nothing to find.

use cntryl_midge::{ConflictPolicy, MidgeError, Transaction};

use crate::adapter::publication::{ChangeEpochs, SnapshotEpoch};

/// What Midge charges for each checked write beside its key and value.
const CHECKED_WRITE_BYTES: usize = 512;
/// The most Midge charges for one commit before refusing it.
const MAX_CHECKED_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct ConflictCheck {
    /// The epoch whose exact family state the transaction started from.
    base: Option<u64>,
    /// Every commit runs in this process's publication order, so one that
    /// lost to another can win when it is tried again.
    ordered: bool,
    /// The commit fails when another one changed a key it writes.
    enabled: bool,
    bytes: usize,
}

impl ConflictCheck {
    pub(super) fn starting_at(epoch: Option<SnapshotEpoch>) -> Self {
        Self {
            base: epoch.and_then(SnapshotEpoch::exact),
            ordered: epoch.is_some(),
            ..Self::default()
        }
    }

    pub(super) fn follow(&mut self, policy: ConflictPolicy) {
        self.enabled = policy == ConflictPolicy::AbortOnWriteConflict;
    }

    pub(super) fn count(&mut self, key: usize, value: usize) {
        self.bytes = self
            .bytes
            .saturating_add(CHECKED_WRITE_BYTES)
            .saturating_add(key)
            .saturating_add(value);
    }

    /// Turns the check off when it has nothing to find. Called inside the
    /// publication mutex, once this commit's publication has begun. Returns
    /// the check Midge still makes.
    pub(super) fn skip_when_first(
        mut self,
        transaction: &mut Transaction,
        epochs: Option<&ChangeEpochs>,
    ) -> Self {
        if self.enabled
            && epochs
                .zip(self.base)
                .is_some_and(|(epochs, base)| epochs.is_first_since(base))
        {
            transaction.set_conflict_policy(ConflictPolicy::LastWriteWins);
            self.enabled = false;
        }
        self
    }

    /// Reports Midge's refusal to check a commit this large as a conflict, so
    /// the caller tries again. Nothing was published.
    pub(super) fn refusal(self, error: MidgeError) -> MidgeError {
        match error {
            MidgeError::ResourceLimit(_)
                if self.enabled && self.ordered && self.bytes > MAX_CHECKED_BYTES =>
            {
                MidgeError::WriteConflict(
                    "another commit finished while a large one was prepared".to_owned(),
                )
            }
            error => error,
        }
    }
}

#[cfg(test)]
#[path = "conflict_check_tests.rs"]
mod tests;

//! Operator feedback waiting for persistence.
//!
//! A read updates the in-memory feedback records and queues the changed
//! records here; it never writes storage. [`Cassie::flush_runtime_feedback`]
//! persists the queue in one commit. The server flushes periodically off the
//! request path, and [`Cassie::shutdown`] flushes once more. Feedback is
//! advisory: records queued when a process stops without shutdown are
//! relearned.

use std::collections::HashMap;

use super::Cassie;
use crate::runtime::{RuntimeFeedbackKey, RuntimeFeedbackMutation, RuntimeFeedbackRecord};
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "feedback_pending_tests.rs"]
mod tests;

/// The latest change per key: `Some` upserts the record, `None` deletes it.
#[derive(Debug, Default)]
pub(crate) struct PendingFeedback {
    entries: HashMap<RuntimeFeedbackKey, Option<RuntimeFeedbackRecord>>,
}

impl PendingFeedback {
    pub(crate) fn queue(&mut self, mutation: RuntimeFeedbackMutation) {
        for key in mutation.deletes {
            self.entries.insert(key, None);
        }
        for (key, record) in mutation.upserts {
            self.entries.insert(key, Some(record));
        }
    }

    fn take(&mut self) -> RuntimeFeedbackMutation {
        let mut mutation = RuntimeFeedbackMutation::default();
        for (key, change) in self.entries.drain() {
            match change {
                Some(record) => mutation.upserts.push((key, record)),
                None => mutation.deletes.push(key),
            }
        }
        mutation
    }

    pub(crate) fn discard(&mut self) {
        self.entries.clear();
    }
}

impl Cassie {
    /// Persists the feedback queued by reads since the last flush, or every
    /// in-memory record when an earlier persistence failed.
    ///
    /// # Errors
    ///
    /// Returns an error when storage rejects the commit; the records stay in
    /// memory and the next flush reconciles them.
    pub fn flush_runtime_feedback(&self) -> Result<(), CassieError> {
        self.flush_pending_feedback(|| {})
    }

    fn flush_pending_feedback(&self, after_take: impl FnOnce()) -> Result<(), CassieError> {
        let _persistence = self.feedback_persistence_lock.lock();
        let mutation = self.feedback_pending.lock().take();
        after_take();
        let reconcile = self
            .feedback_reconciliation_required
            .load(std::sync::atomic::Ordering::SeqCst);
        if mutation.upserts.is_empty() && mutation.deletes.is_empty() && !reconcile {
            return Ok(());
        }
        self.persist_runtime_feedback_mutation(&mutation)
    }
}

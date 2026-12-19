//! Backend-targeted aggregate cancellation pauses owned by a Cassie instance.

use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Weak};

use cassie_runtime::controls::test_pause::aggregate::QueryAggregateTestPause;
use cassie_runtime::CassieError;

/// Owns a pending pause on one backend until the backend claims it.
#[doc(hidden)]
#[must_use]
pub struct QueryAggregateTestPauseGuard {
    pub(super) runtime: Weak<super::RuntimeState>,
    pub(super) process_id: i32,
    pub(super) pause: Arc<QueryAggregateTestPause>,
}

impl Drop for QueryAggregateTestPauseGuard {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.upgrade() {
            runtime.clear_backend_aggregate_pause(self.process_id, &self.pause);
        }
    }
}

/// Install a one-shot retained-input pause for a specific Cassie backend.
///
/// This existing diagnostic hook targets the supplied instance and backend
/// identity. A claimed pause follows its query handle and its clones.
///
/// # Errors
///
/// Returns an error if the backend identity is invalid or already has a pause.
#[doc(hidden)]
pub fn pause_next_query_after_aggregate_input(
    cassie: &crate::app::Cassie,
    process_id: i32,
    secret_key: impl Into<super::PgwireSecretKey>,
) -> Result<(QueryAggregateTestPauseGuard, Receiver<()>, SyncSender<()>), CassieError> {
    cassie
        .runtime
        .pause_backend_after_aggregate_input(process_id, &secret_key.into())
}

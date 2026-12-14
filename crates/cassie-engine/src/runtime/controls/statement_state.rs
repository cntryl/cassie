//! State one statement's execution controls share across clones, released
//! with the last clone so its reservations end with the statement.

use super::{Arc, Instant, OrderedJoinCounts};

#[derive(Debug, Default)]
pub(super) struct OrderedReadObservation {
    pub(super) join: Option<OrderedJoinCounts>,
    pub(super) proof: Option<(usize, &'static str)>,
    pub(super) column_vector_top_k: bool,
}

pub(super) type ExecutorCache = parking_lot::Mutex<Option<Box<dyn std::any::Any + Send>>>;

#[derive(Debug, Default)]
pub(super) struct StatementControlState {
    pub(super) rest_deadline: Option<Instant>,
    // A plain SQL request needs neither the graph cache nor an EXPLAIN observer.
    pub(super) executor: std::sync::OnceLock<Arc<ExecutorCache>>,
    pub(super) typed_predicates: std::sync::OnceLock<Arc<ExecutorCache>>,
    pub(super) ordered_join: Option<Arc<parking_lot::Mutex<OrderedReadObservation>>>,
    /// Shared with every derivation of the statement's controls.
    pub(super) work: Arc<crate::runtime::StatementWork>,
}

impl StatementControlState {
    pub(super) fn executor(&self) -> &Arc<ExecutorCache> {
        self.executor.get_or_init(Arc::default)
    }

    pub(super) fn typed_predicates(&self) -> &Arc<ExecutorCache> {
        self.typed_predicates.get_or_init(Arc::default)
    }
}

//! Native request owners for adapter fixtures.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};

use super::StorageRequestContext;
use cassie_runtime::controls::scan_control::current_query_scan_control_scope;
use cassie_runtime::controls::scan_control::QueryScanControlScope;

const DEFAULT_BUDGET: usize = 10 * 1024 * 1024;
const HANG_GUARD: Duration = Duration::from_secs(30);

pub(super) struct TestRequest {
    pub(super) deadline: Option<Instant>,
    cancellation: RequestCancellation,
    memory: RequestMemory,
    scan_control: Option<Arc<QueryScanControlScope>>,
}

impl Default for TestRequest {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET)
    }
}

impl TestRequest {
    pub(super) fn with_budget(budget: usize) -> Self {
        let mut owner = Self::without_deadline(budget);
        owner.deadline = Instant::now().checked_add(HANG_GUARD);
        owner
    }

    pub(super) fn without_deadline(budget: usize) -> Self {
        Self {
            deadline: None,
            cancellation: RequestCancellation::new(),
            memory: RequestMemory::new(budget),
            scan_control: current_query_scan_control_scope(),
        }
    }

    /// A request with `budget` that also draws on a pool of `pool` bytes.
    pub(super) fn with_pool(budget: usize, pool: usize) -> Self {
        let mut owner = Self::with_budget(budget);
        owner.memory = RequestMemory::with_shared_budget(budget, &RequestMemory::new(pool));
        owner
    }

    pub(super) fn with_cancellation(cancellation: RequestCancellation) -> Self {
        Self::with_budget(DEFAULT_BUDGET).using_cancellation(cancellation)
    }

    pub(super) fn using_cancellation(mut self, cancellation: RequestCancellation) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub(super) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(super) fn context(&self) -> StorageRequestContext<'_> {
        StorageRequestContext::new(
            None,
            Interruption::new(self.deadline, &self.cancellation),
            &self.memory,
        )
        .with_scan_control(self.scan_control.as_deref())
    }

    pub(super) fn peak_query_memory_bytes(&self) -> usize {
        self.memory.peak_bytes()
    }

    pub(super) fn current_query_memory_bytes(&self) -> usize {
        self.memory.current_bytes()
    }

    pub(super) fn memory_refusals(&self) -> usize {
        self.memory.budget_refusal_revision()
    }
}

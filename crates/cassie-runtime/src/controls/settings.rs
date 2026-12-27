//! Inputs that fix a request's limits when its controls are created.

use std::time::Instant;

/// Rows an operator processes between batch boundaries.
pub const DEFAULT_BATCH_SIZE: usize = 1024;

/// The limits and ambient facts a request's controls are created from.
///
/// The engine converts its configured runtime limits into these settings at
/// the moment it creates controls, so the ambient REST deadline is the one
/// enclosing that request.
#[derive(Debug, Clone, Copy)]
pub struct ExecutionSettings {
    /// Statement timeout in milliseconds; zero disables the deadline.
    pub query_timeout_ms: u64,
    /// Rows a result may hold before the request fails; `usize::MAX` for no limit.
    pub max_result_rows: usize,
    /// Bytes of accounted query memory the request may hold.
    pub query_memory_budget_bytes: usize,
    /// Recursive CTE iterations allowed before the request fails.
    pub cte_recursion_depth: usize,
    /// Deadline of an enclosing REST request, if any.
    pub rest_deadline: Option<Instant>,
    /// Element type of a built-in array type, used when results describe arrays.
    pub builtin_array_element_oid: fn(u32) -> Option<u32>,
}

impl Default for ExecutionSettings {
    fn default() -> Self {
        Self {
            query_timeout_ms: 30_000,
            max_result_rows: usize::MAX,
            query_memory_budget_bytes: cassie_core::request::DEFAULT_QUERY_MEMORY_BUDGET_BYTES,
            cte_recursion_depth: usize::MAX,
            rest_deadline: None,
            builtin_array_element_oid: |_| None,
        }
    }
}

impl From<&ExecutionSettings> for ExecutionSettings {
    fn from(settings: &ExecutionSettings) -> Self {
        *settings
    }
}

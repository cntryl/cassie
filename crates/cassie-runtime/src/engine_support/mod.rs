//! Generic engine support: bounded metric labels, saturating counters, and worker leases.
//! Nothing here depends on the engine's `Cassie` state, errors, or storage adapters.
pub mod counters;
pub mod metrics;
pub mod worker_limits;

pub use counters::{adjust_signed, current_time_millis, touch};
pub use metrics::{
    duration_ms, increment_boundary_counter, increment_boundary_latency, increment_bounded_metric,
    status_class, REST_METRIC_OVERFLOW_LABEL,
};
pub use worker_limits::WorkerLease;

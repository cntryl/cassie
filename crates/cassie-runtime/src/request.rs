//! Request-scoped execution policy shared by the Cassie engine and subsystems.
mod control_state;
mod lane_checks;
mod memory_observation;
mod partial_explain;
mod temporal_slot;

pub use control_state::RequestControlState;
pub use lane_checks::{deadline_due, DEADLINE_CHECK_LANES};
pub use memory_observation::QueryMemoryObservation;
pub use partial_explain::{ExplainPhase, ExplainPhaseCheckpoint};
pub use temporal_slot::TemporalSlot;

#[cfg(test)]
#[path = "request/tests.rs"]
mod tests;

//! Aggregate accumulator state transitions, independent of the engine executor.
//!
//! Failures are reported as [`AggregateError`]; the engine maps them to its
//! query error with the original message text and SQLSTATE.

pub mod bitwise;
pub mod boolean;
pub mod error;
pub mod hypothetical;
pub mod interval;
pub mod numeric;
pub mod regression;
pub mod statistical;

pub use error::AggregateError;

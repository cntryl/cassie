//! Errors raised by aggregate accumulator transitions.

use cassie_core::types::extended::TypeInputError;

/// A failure from an aggregate accumulator. The engine maps each variant to
/// its query error, preserving the message text and SQLSTATE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AggregateError {
    /// A message-only failure reported as a general query error.
    General(String),
    /// A typed input failure that carries its own SQLSTATE.
    TypeInput(TypeInputError),
}

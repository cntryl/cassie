//! Errors raised by aggregate accumulator transitions.

use cassie_core::request::accounted::AccountingError;
use cassie_core::types::extended::TypeInputError;
use cassie_core::types::FloatInputError;

/// A failure from an aggregate accumulator. The engine maps each variant to
/// its query error, preserving the message text and SQLSTATE.
#[derive(Debug)]
pub enum AggregateError {
    /// A message-only failure reported as a general query error.
    General(String),
    /// A typed input failure that carries its own SQLSTATE.
    TypeInput(TypeInputError),
    /// A resource bound that the aggregate cannot represent.
    ResourceLimit(String),
    /// A floating-point input outside the accepted range.
    FloatInput(FloatInputError),
    /// A retained-memory accounting overflow.
    Accounting(AccountingError),
}

impl From<AccountingError> for AggregateError {
    fn from(error: AccountingError) -> Self {
        Self::Accounting(error)
    }
}

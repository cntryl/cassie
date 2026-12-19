//! Failures raised by ordering key builders before the engine maps them.
use cassie_core::request::accounted::AccountingError;
use std::collections::TryReserveError;

/// A failure while building or bounding an ordering key.
#[derive(Debug)]
pub enum SortKeyError {
    /// A controlled key was presented in a shape the builder does not accept.
    Execution(String),
    /// An admitted size or directory bound was exceeded.
    ResourceLimit(String),
    /// The allocator refused a reservation for the key workspace.
    Allocation(TryReserveError),
    /// Size accounting overflowed or was refused by the request budget.
    Accounting(AccountingError),
}

impl From<AccountingError> for SortKeyError {
    fn from(error: AccountingError) -> Self {
        Self::Accounting(error)
    }
}

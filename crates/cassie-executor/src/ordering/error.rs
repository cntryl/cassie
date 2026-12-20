//! Failures raised by ordering key builders before the engine maps them.
use cassie_core::request::accounted::AccountingError;
use cassie_runtime::CassieError;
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

impl From<SortKeyError> for CassieError {
    fn from(error: SortKeyError) -> Self {
        match error {
            SortKeyError::Execution(message) => Self::Execution(message),
            SortKeyError::ResourceLimit(message) => Self::ResourceLimit(message),
            SortKeyError::Allocation(error) => {
                cassie_runtime::memory::owned::allocation_error(&error)
            }
            SortKeyError::Accounting(error) => error.into(),
        }
    }
}

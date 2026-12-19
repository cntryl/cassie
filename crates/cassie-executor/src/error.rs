//! The executor failure and its conversions to and from the shared query error.

use crate::aggregate::AggregateError;
use cassie_runtime::CassieError;

/// The executor's failure: arithmetic, general and workspace refusals, or a query error.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("value out of range: overflow")]
    FloatPowerOverflow,

    #[error("value out of range: underflow")]
    FloatPowerUnderflow,

    #[error("{0}")]
    General(String),

    #[error("query memory budget exceeded: {} > {}", .0.requested, .0.budget)]
    SortRunWorkspaceRefused(cassie_core::request::MemoryBudgetError),

    #[error(transparent)]
    Cassie(#[from] cassie_runtime::CassieError),
}

impl From<cassie_storage::StorageError> for QueryError {
    fn from(error: cassie_storage::StorageError) -> Self {
        Self::Cassie(error.into())
    }
}

impl From<cassie_runtime::result::ResultRenderError> for QueryError {
    fn from(error: cassie_runtime::result::ResultRenderError) -> Self {
        Self::Cassie(error.into())
    }
}

impl From<AggregateError> for QueryError {
    fn from(error: AggregateError) -> Self {
        match error {
            AggregateError::General(message) => Self::General(message),
            AggregateError::TypeInput(error) => Self::Cassie(CassieError::TypeInput(error)),
            AggregateError::ResourceLimit(message) => {
                Self::Cassie(CassieError::ResourceLimit(message))
            }
            AggregateError::FloatInput(error) => Self::Cassie(CassieError::FloatInput(error)),
            AggregateError::Accounting(error) => Self::Cassie(error.into()),
        }
    }
}

impl From<QueryError> for CassieError {
    fn from(value: QueryError) -> Self {
        match value {
            QueryError::FloatPowerOverflow => {
                CassieError::TypeInput(cassie_core::types::extended::TypeInputError::new(
                    "22003",
                    "value out of range: overflow".into(),
                ))
            }
            QueryError::FloatPowerUnderflow => {
                CassieError::TypeInput(cassie_core::types::extended::TypeInputError::new(
                    "22003",
                    "value out of range: underflow".into(),
                ))
            }
            QueryError::General(message)
                if message.eq_ignore_ascii_case("query timeout exceeded") =>
            {
                CassieError::DeadlineExceeded
            }
            QueryError::General(message) if message.eq_ignore_ascii_case("query canceled") => {
                CassieError::QueryCanceled
            }
            QueryError::General(message)
                if message.starts_with("query memory budget exceeded:") =>
            {
                CassieError::ResourceLimit(message)
            }
            QueryError::General(message)
                if message.starts_with("query result row limit exceeded:") =>
            {
                CassieError::ResourceLimit(message)
            }
            QueryError::General(message) => CassieError::Execution(message),
            QueryError::SortRunWorkspaceRefused(error) => {
                cassie_runtime::controls::memory_budget_error(error)
            }
            QueryError::Cassie(error) => error,
        }
    }
}

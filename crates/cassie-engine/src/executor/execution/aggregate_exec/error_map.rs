//! Maps `cassie-executor` aggregate failures to the engine query error.

use crate::executor::QueryError;
use cassie_executor::aggregate::AggregateError;
use cassie_runtime::CassieError;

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

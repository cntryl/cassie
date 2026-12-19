//! Maps `cassie-executor` aggregate failures to the engine query error.

use crate::app::CassieError;
use crate::executor::QueryError;
use cassie_executor::aggregate::AggregateError;

impl From<AggregateError> for QueryError {
    fn from(error: AggregateError) -> Self {
        match error {
            AggregateError::General(message) => Self::General(message),
            AggregateError::TypeInput(error) => Self::Cassie(CassieError::TypeInput(error)),
        }
    }
}

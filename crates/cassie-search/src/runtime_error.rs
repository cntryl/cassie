//! Conversion of search query failures into the shared query error.

use cassie_runtime::CassieError;

use crate::query::{ResolveError, SearchQueryError};

impl From<SearchQueryError> for CassieError {
    fn from(error: SearchQueryError) -> Self {
        match error {
            SearchQueryError::InvalidParameter(message) => Self::InvalidParameterValue(message),
            SearchQueryError::ResourceLimit(message) => Self::ResourceLimit(message),
        }
    }
}

impl From<ResolveError<CassieError>> for CassieError {
    fn from(error: ResolveError<CassieError>) -> Self {
        match error {
            ResolveError::Query(error) => Self::from(error),
            ResolveError::Vocabulary(error) => error,
        }
    }
}

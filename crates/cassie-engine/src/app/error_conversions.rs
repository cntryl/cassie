//! Conversions from engine-owned failures into the shared query error.

use cassie_runtime::{CassieError, DiagnosticError};

use crate::executor::QueryError;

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

impl From<crate::config::CassieRuntimeConfigError> for CassieError {
    fn from(value: crate::config::CassieRuntimeConfigError) -> Self {
        CassieError::Configuration(value.to_string())
    }
}

/// Reports a SQL syntax or semantic failure as the query error.
pub(crate) fn sql_error(value: crate::sql::SqlError) -> CassieError {
    match value.kind() {
        crate::sql::SqlErrorKind::Syntax => value.position().map_or_else(
            || CassieError::InvalidQuery(value.to_string()),
            |position| {
                DiagnosticError::new("42601", value.to_string())
                    .with_position(position)
                    .into()
            },
        ),
        crate::sql::SqlErrorKind::NumericRange
        | crate::sql::SqlErrorKind::DuplicateColumn
        | crate::sql::SqlErrorKind::UndefinedFunction => CassieError::Execution(value.to_string()),
        crate::sql::SqlErrorKind::UndefinedObject => {
            CassieError::from(DiagnosticError::new("42704", value.to_string()))
        }
        crate::sql::SqlErrorKind::Unsupported => unsupported_sql_error(&value),
        crate::sql::SqlErrorKind::ResourceLimit => CassieError::ResourceLimit(value.to_string()),
        crate::sql::SqlErrorKind::InvalidParameterValue => {
            CassieError::InvalidParameterValue(value.to_string())
        }
        crate::sql::SqlErrorKind::DatatypeMismatch => {
            CassieError::from(DiagnosticError::new("42804", value.to_string()))
        }
        crate::sql::SqlErrorKind::Diagnostic(sql_state) => {
            CassieError::from(DiagnosticError::new(sql_state, value.to_string()))
        }
    }
}

fn unsupported_sql_error(parse_error: &crate::sql::SqlError) -> CassieError {
    let error = CassieError::Unsupported(parse_error.to_string());
    if parse_error.position().is_none()
        && parse_error.detail().is_none()
        && parse_error.hint().is_none()
    {
        return error;
    }
    let mut diagnostic = DiagnosticError::new("0A000", error.to_string());
    diagnostic.position = parse_error.position();
    diagnostic.detail = parse_error.detail().map(str::to_owned);
    diagnostic.hint = parse_error.hint().map(str::to_owned);
    diagnostic.into()
}

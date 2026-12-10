//! PostgreSQL diagnostics that carry `DETAIL` and `HINT` fields.

/// An error whose SQLSTATE, message, detail and hint are reported as given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticError {
    pub sql_state: &'static str,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub position: Option<usize>,
}

impl DiagnosticError {
    #[must_use]
    pub fn new(sql_state: &'static str, message: impl Into<String>) -> Self {
        Self {
            sql_state,
            message: message.into(),
            detail: None,
            hint: None,
            position: None,
        }
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn with_position(mut self, position: usize) -> Self {
        self.position = Some(position);
        self
    }
}

impl From<DiagnosticError> for super::CassieError {
    fn from(error: DiagnosticError) -> Self {
        Self::Diagnostic(Box::new(error))
    }
}

pub(super) fn unsupported_sql_error(parse_error: &crate::sql::SqlError) -> super::CassieError {
    let error = super::CassieError::Unsupported(parse_error.to_string());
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

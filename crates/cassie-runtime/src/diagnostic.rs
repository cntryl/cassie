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

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct CassieErrorDescriptor {
    pub http_status: u16,
    pub sql_state: &'static str,
    pub message: String,
    pub table: Option<String>,
    pub column: Option<String>,
    pub constraint: Option<String>,
}

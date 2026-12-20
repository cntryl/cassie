//! Conversion of explicit diagnostics into the query error.

use crate::DiagnosticError;

impl From<DiagnosticError> for super::CassieError {
    fn from(error: DiagnosticError) -> Self {
        Self::Diagnostic(Box::new(error))
    }
}

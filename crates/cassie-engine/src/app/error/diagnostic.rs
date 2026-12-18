use cassie_runtime::DiagnosticError;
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

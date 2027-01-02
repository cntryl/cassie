//! The statement span of a Simple Query `COPY`, `BACKUP` or `RESTORE`.

use super::super::statement_trace;
use super::super::trace_parent::leading_remote_parent;
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

/// A span for the statements this path handles, or none for any other. The
/// parent comes from the submitted text, which the split `statement` omits.
pub(in super::super) fn span(statement: &str, frontend_sql: &str) -> Span {
    let Some(operation) = operation_name(statement) else {
        return Span::none();
    };
    let span = statement_trace::simple_statement_span(operation);
    if !span.is_disabled() {
        if let Some(parent) = leading_remote_parent(frontend_sql) {
            let _ = span.set_parent(parent);
        }
    }
    span
}

/// Marks the current statement failed with the SQLSTATE sent to the client.
pub(super) fn record_failure(code: &str) {
    let span = Span::current();
    span.record("otel.status_code", "ERROR");
    span.record("db.response.status_code", code);
}

fn operation_name(statement: &str) -> Option<&'static str> {
    if super::parse_database_copy_command(statement).is_some() {
        let backup = statement
            .split_ascii_whitespace()
            .next()
            .is_some_and(|keyword| keyword.eq_ignore_ascii_case("backup"));
        return Some(if backup { "BACKUP" } else { "RESTORE" });
    }
    statement
        .split_ascii_whitespace()
        .next()
        .and_then(|word| word.split('(').next())
        .is_some_and(|keyword| keyword.eq_ignore_ascii_case("copy"))
        .then_some("COPY")
}

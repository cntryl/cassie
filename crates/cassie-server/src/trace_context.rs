//! Keeps a traced operation's span current across worker threads and ends it
//! when the operation does.

use opentelemetry::trace::TraceContextExt as _;
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

/// Target of the spans this server creates for export.
pub const TRACE_TARGET: &str = "cassie::otel";

static TABLE_NAMES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Opt in to plain table names on statement summaries only.
///
/// # Errors
/// Returns an error for an invalid Boolean setting.
pub fn configure_table_names(value: Option<&str>) -> Result<(), &'static str> {
    let enabled = match value {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err("CASSIE_OTEL_TABLE_NAMES must be true or false"),
    };
    let _ = TABLE_NAMES.set(enabled);
    Ok(())
}

pub(crate) fn table_names_enabled() -> bool {
    TABLE_NAMES.get().copied().unwrap_or(false)
}

/// Opt-in pgwire statement duration and slow-query diagnostics.
pub mod slow_statement;

/// Runs `operation` under the span that is current here, on whichever thread
/// eventually calls it, so the storage work it performs becomes a child.
pub(crate) fn in_current_span<T>(operation: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let span = Span::current();
    let traced = span
        .metadata()
        .is_some_and(|metadata| metadata.target() == TRACE_TARGET);
    move || {
        let dispatch = traced
            .then(|| span.with_subscriber(|(_, dispatch)| dispatch.clone()))
            .flatten();
        match dispatch {
            Some(dispatch) => {
                tracing::dispatcher::with_default(&dispatch, || span.in_scope(operation))
            }
            None => operation(),
        }
    }
}

/// Ends and exports `span` now.
///
/// Midge keeps the last commit's span open until the next write to the same
/// family, so that a later flush can link to it. That reference also holds the
/// parent open, which would otherwise delay the statement's export.
pub fn finish_span(span: Span) {
    if !span.is_disabled() {
        span.context().span().end();
    }
    drop(span);
}

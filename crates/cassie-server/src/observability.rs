#[cfg(test)]
use std::time::Duration;

use cassie::trace_context::{finish_span, slow_statement, TRACE_TARGET};
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::trace;
use tracing_subscriber::prelude::*;
use url::Url;

mod trace_export;
use trace_export::{
    build_provider, log_filter, trace_layer, TraceConfig, EXPORT_TIMEOUT, SHUTDOWN_TIMEOUT,
};
mod identity;
pub(super) mod metrics;
mod storage_spans;
#[cfg(test)]
mod tests;

impl TraceConfig {
    fn from_env_reader(
        reader: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, &'static str> {
        if !telemetry_enabled(&reader)? {
            return Ok(None);
        }
        let endpoint = otlp_endpoint(&reader, "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")?;
        let sample_ratio = reader("CASSIE_OTEL_SAMPLE_RATIO")
            .as_deref()
            .unwrap_or("1")
            .parse::<f64>()
            .ok()
            .filter(|ratio| (0.0..=1.0).contains(ratio))
            .ok_or("CASSIE_OTEL_SAMPLE_RATIO must be between 0 and 1")?;
        let storage_spans = match reader("CASSIE_OTEL_STORAGE_SPANS").as_deref() {
            None | Some("true") => true,
            Some("false") => false,
            Some(_) => return Err("CASSIE_OTEL_STORAGE_SPANS must be true or false"),
        };
        Ok(Some(Self {
            endpoint,
            sample_ratio,
            storage_spans,
        }))
    }
}

fn telemetry_enabled(reader: &impl Fn(&str) -> Option<String>) -> Result<bool, &'static str> {
    match reader("OTEL_ENABLED").as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err("OTEL_ENABLED must be true or false"),
    }
}

fn otlp_endpoint(
    reader: &impl Fn(&str) -> Option<String>,
    signal_endpoint: &str,
) -> Result<Url, &'static str> {
    const INVALID_ORIGIN: &str = "OTLP endpoint must be an HTTP(S) gRPC origin";
    let value = reader(signal_endpoint)
        .or_else(|| reader("OTEL_EXPORTER_OTLP_ENDPOINT"))
        .unwrap_or_else(|| "http://localhost:4317".to_owned());
    let endpoint = Url::parse(&value).map_err(|_| INVALID_ORIGIN)?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.path() != "/"
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(INVALID_ORIGIN);
    }
    Ok(endpoint)
}

/// Why export is on or off, as reported once at startup.
struct ExportStatus {
    enabled: bool,
    reason: &'static str,
    /// An OTLP endpoint is configured, but nothing will be sent to it.
    endpoint_ignored: bool,
}

impl ExportStatus {
    fn new(
        reader: impl Fn(&str) -> Option<String>,
        configured: Result<bool, &'static str>,
    ) -> Self {
        let (enabled, reason) = match configured {
            Ok(true) => (true, "OTEL_ENABLED is true"),
            Ok(false) if reader("OTEL_ENABLED").is_some() => (false, "OTEL_ENABLED is false"),
            Ok(false) => (false, "OTEL_ENABLED is not set"),
            Err(reason) => (false, reason),
        };
        let has_endpoint = [
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        ]
        .into_iter()
        .any(|name| reader(name).is_some_and(|value| !value.is_empty()));
        Self {
            enabled,
            reason,
            endpoint_ignored: !enabled && has_endpoint,
        }
    }

    fn report(&self) {
        let export = if self.enabled { "enabled" } else { "disabled" };
        tracing::info!(export, reason = self.reason, "OTLP export state");
        if self.endpoint_ignored {
            tracing::warn!(
                reason = self.reason,
                "An OTLP endpoint is set but export is disabled; set OTEL_ENABLED=true to export"
            );
        }
    }
}

pub(super) fn init() -> Option<trace::SdkTracerProvider> {
    let read = |key: &str| std::env::var(key).ok();
    let table_names =
        cassie::trace_context::configure_table_names(read("CASSIE_OTEL_TABLE_NAMES").as_deref());
    let slow_threshold =
        slow_statement::configure(read("CASSIE_OTEL_SLOW_STATEMENT_MS").as_deref());
    let configured = TraceConfig::from_env_reader(read).and_then(|config| {
        config
            .map(|config| Ok((build_provider(&config)?, config.storage_spans)))
            .transpose()
    });
    let status = ExportStatus::new(
        read,
        configured
            .as_ref()
            .map(Option::is_some)
            .map_err(|reason| *reason),
    );

    let logs = tracing_subscriber::fmt::layer().with_filter(log_filter());
    let provider = if let Ok(Some((provider, storage_spans))) = configured {
        tracing_subscriber::registry()
            .with(logs)
            .with(trace_layer(provider.tracer("cassie"), storage_spans))
            .init();
        Some(provider)
    } else {
        tracing_subscriber::registry().with(logs).init();
        None
    };
    status.report();
    if let Err(reason) = table_names {
        tracing::warn!(reason, "Table names omitted from statement summaries");
    }
    if let Err(reason) = slow_threshold {
        tracing::warn!(reason, "slow statement diagnostics disabled");
    }
    provider
}

/// Runs background work under its own root span.
pub(super) fn startup_recovery<T, E>(work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    let span = tracing::info_span!(
        target: "cassie::otel",
        parent: None,
        "cassie.startup_recovery",
        otel.kind = "internal",
        otel.status_code = tracing::field::Empty,
    );
    let result = span.in_scope(work);
    if result.is_err() {
        span.record("otel.status_code", "ERROR");
    }
    finish_span(span);
    result
}

pub(super) fn shutdown(provider: Option<trace::SdkTracerProvider>) {
    if let Some(provider) = provider {
        if provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT).is_err() {
            tracing::warn!("OTLP trace export did not finish during shutdown");
        }
    }
}

use std::time::Duration;

use opentelemetry::{trace::TracerProvider, KeyValue};
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithTonicConfig};
use opentelemetry_sdk::{trace, Resource};
use tracing_subscriber::{
    filter::{filter_fn, LevelFilter, Targets},
    prelude::*,
};
use url::Url;

pub(super) mod metrics;
#[cfg(test)]
mod tests;

const EXPORT_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const TRACE_TARGET: &str = "cassie::otel";

struct TraceConfig {
    endpoint: Url,
    sample_ratio: f64,
}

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
        Ok(Some(Self {
            endpoint,
            sample_ratio,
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

pub(super) fn init() -> Option<trace::SdkTracerProvider> {
    let configured = TraceConfig::from_env_reader(|key| std::env::var(key).ok())
        .and_then(|config| config.map(|config| build_provider(&config)).transpose());

    let logs = tracing_subscriber::fmt::layer().with_filter(log_filter());
    match configured {
        Ok(Some(provider)) => {
            tracing_subscriber::registry()
                .with(logs)
                .with(trace_layer(provider.tracer("cassie")))
                .init();
            Some(provider)
        }
        fallback => {
            tracing_subscriber::registry().with(logs).init();
            if let Err(reason) = fallback {
                tracing::warn!(reason, "OTLP trace export disabled");
            }
            None
        }
    }
}

fn log_filter() -> Targets {
    Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target(TRACE_TARGET, LevelFilter::OFF)
}

fn build_provider(config: &TraceConfig) -> Result<trace::SdkTracerProvider, &'static str> {
    let mut builder = SpanExporter::builder()
        .with_tonic()
        .with_endpoint(config.endpoint.as_str())
        .with_timeout(EXPORT_TIMEOUT);
    if config.endpoint.scheme() == "https" {
        builder =
            builder.with_tls_config(tonic::transport::ClientTlsConfig::new().with_native_roots());
    }
    let exporter = builder
        .build()
        .map_err(|_| "OTLP gRPC exporter setup failed")?;
    let batch = trace::BatchSpanProcessor::builder(exporter)
        .with_batch_config(
            trace::BatchConfigBuilder::default()
                .with_max_queue_size(1_024)
                .with_max_export_batch_size(256)
                .with_scheduled_delay(Duration::from_secs(2))
                .build(),
        )
        .build();
    Ok(trace::SdkTracerProvider::builder()
        .with_resource(resource())
        .with_sampler(trace::Sampler::TraceIdRatioBased(config.sample_ratio))
        .with_span_processor(batch)
        .build())
}

fn resource() -> Resource {
    Resource::builder_empty()
        .with_attributes([
            KeyValue::new("service.name", "cassie"),
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
        ])
        .build()
}

fn trace_layer<S>(tracer: trace::SdkTracer) -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
{
    tracing_opentelemetry::layer()
        .with_tracer(tracer)
        .with_location(false)
        .with_target(false)
        .with_threads(false)
        .with_tracked_inactivity(false)
        .with_error_events_to_status(false)
        .with_filter(filter_fn(|metadata| {
            metadata.is_span() && metadata.target() == TRACE_TARGET
        }))
}

pub(super) fn shutdown(provider: Option<trace::SdkTracerProvider>) {
    if let Some(provider) = provider {
        if provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT).is_err() {
            tracing::warn!("OTLP trace export did not finish during shutdown");
        }
    }
}

//! Shared production trace exporter and sampler used by the server and its wire tests.
use super::{identity, slow_statement, storage_spans, TRACE_TARGET};
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithTonicConfig};
use opentelemetry_sdk::trace;
use std::time::Duration;
use tracing_subscriber::{
    filter::{filter_fn, FilterExt as _, LevelFilter, Targets},
    layer::Filter,
    prelude::*,
    registry::LookupSpan,
};
use url::Url;

#[cfg(test)]
#[path = "tests/collector.rs"]
pub(super) mod collector;
#[cfg(test)]
pub(super) use collector::export_traces;

pub(super) const EXPORT_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct TraceConfig {
    pub(super) endpoint: Url,
    pub(super) sample_ratio: f64,
    pub(super) storage_spans: bool,
}

pub(super) fn log_filter<S>() -> impl Filter<S>
where
    S: tracing::Subscriber + for<'span> LookupSpan<'span>,
{
    Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target(TRACE_TARGET, LevelFilter::OFF)
        .and(filter_fn(|metadata| !storage_spans::is_storage(metadata)))
}

pub(super) fn build_provider(
    config: &TraceConfig,
) -> Result<trace::SdkTracerProvider, &'static str> {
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
        .with_resource(identity::resource())
        .with_sampler(SlowStatementSampler(trace::Sampler::ParentBased(Box::new(
            trace::Sampler::TraceIdRatioBased(config.sample_ratio),
        ))))
        .with_span_processor(batch)
        .build())
}

#[derive(Debug, Clone)]
struct SlowStatementSampler(trace::Sampler);

impl trace::ShouldSample for SlowStatementSampler {
    fn should_sample(
        &self,
        parent_context: Option<&opentelemetry::Context>,
        trace_id: opentelemetry::trace::TraceId,
        name: &str,
        span_kind: &opentelemetry::trace::SpanKind,
        attributes: &[opentelemetry::KeyValue],
        links: &[opentelemetry::trace::Link],
    ) -> trace::SamplingResult {
        let sampler = if name == slow_statement::ROOT_NAME {
            &trace::Sampler::AlwaysOn
        } else {
            &self.0
        };
        sampler.should_sample(parent_context, trace_id, name, span_kind, attributes, links)
    }
}

pub(super) fn trace_layer<S>(
    tracer: trace::SdkTracer,
    storage: bool,
) -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'span> LookupSpan<'span>,
{
    let export = tracing_opentelemetry::layer()
        .with_tracer(tracer)
        .with_location(false)
        .with_target(false)
        .with_threads(false)
        .with_tracked_inactivity(false)
        .with_error_events_to_status(false);
    storage_spans::EndStorageSpans
        .and_then(export)
        .with_filter(filter_fn(move |metadata| {
            metadata.is_span()
                && (metadata.target() == TRACE_TARGET
                    || (storage && storage_spans::is_storage(metadata)))
        }))
}

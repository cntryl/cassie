use std::sync::Arc;
use std::time::Duration;

use cassie::runtime::{RuntimeMetricsSnapshot, RuntimeState};
use cassie::trace_context::slow_statement;
use opentelemetry::metrics::{AsyncInstrument, MeterProvider as _};
use opentelemetry_otlp::{MetricExporter, WithExportConfig, WithTonicConfig};
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};
use url::Url;

use super::{identity::resource, otlp_endpoint, telemetry_enabled, EXPORT_TIMEOUT};

#[cfg(test)]
mod tests;

const COLLECTION_INTERVAL: Duration = Duration::from_secs(60);

struct MetricsConfig {
    endpoint: Url,
}

impl MetricsConfig {
    fn from_env_reader(
        reader: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, &'static str> {
        if !telemetry_enabled(&reader)? {
            return Ok(None);
        }
        let endpoint = otlp_endpoint(&reader, "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT")?;
        Ok(Some(Self { endpoint }))
    }
}

pub(crate) fn init(runtime: &Arc<RuntimeState>) -> Option<SdkMeterProvider> {
    let configured =
        MetricsConfig::from_env_reader(|key| std::env::var(key).ok()).and_then(|config| {
            config
                .map(|config| build_provider(&config, runtime, EXPORT_TIMEOUT))
                .transpose()
        });
    match configured {
        Ok(provider) => {
            if let Some(provider) = &provider {
                let meter = provider.meter("cassie");
                let duration = meter
                    .f64_histogram("cassie.pgwire.observed_statement.duration")
                    .with_description(
                        "Elapsed pgwire statement time when slow observation is enabled",
                    )
                    .with_unit("ms")
                    .build();
                slow_statement::install_duration_metric(duration);
                meter
                    .u64_observable_counter("cassie.pgwire.slow_statements")
                    .with_description("Completed pgwire statements at or above the slow threshold")
                    .with_unit("{statement}")
                    .with_callback(|observer| observer.observe(slow_statement::crossings(), &[]))
                    .build();
            }
            provider
        }
        Err(reason) => {
            tracing::warn!(reason, "OTLP metrics export disabled");
            None
        }
    }
}

fn build_provider(
    config: &MetricsConfig,
    runtime: &Arc<RuntimeState>,
    export_timeout: Duration,
) -> Result<SdkMeterProvider, &'static str> {
    let mut builder = MetricExporter::builder()
        .with_tonic()
        .with_endpoint(config.endpoint.as_str())
        .with_temporality(Temporality::Cumulative)
        .with_timeout(export_timeout);
    if config.endpoint.scheme() == "https" {
        builder =
            builder.with_tls_config(tonic::transport::ClientTlsConfig::new().with_native_roots());
    }
    let exporter = builder
        .build()
        .map_err(|_| "OTLP gRPC exporter setup failed")?;
    let reader = PeriodicReader::builder(exporter)
        .with_interval(COLLECTION_INTERVAL)
        .build();
    let provider = SdkMeterProvider::builder()
        .with_resource(resource())
        .with_reader(reader)
        .build();
    let meter = provider.meter("cassie");
    meter
        .u64_observable_gauge("cassie.pgwire.active_sessions")
        .with_description(
            "Active admitted pgwire connection handlers including startup and authentication",
        )
        .with_unit("{session}")
        .with_callback(observe(runtime, |snapshot| snapshot.pgwire.active_sessions))
        .build();
    meter
        .u64_observable_gauge("cassie.query.active")
        .with_description("Current running queries")
        .with_unit("{query}")
        .with_callback(observe(runtime, |snapshot| {
            snapshot.runtime.running_queries
        }))
        .build();
    meter
        .u64_observable_gauge("cassie.query.accounted_memory")
        .with_description("Current bytes in the runtime's query memory observation")
        .with_unit("By")
        .with_callback(observe(runtime, |snapshot| {
            snapshot.query.current_accounted_memory_bytes
        }))
        .build();
    meter
        .u64_observable_counter("cassie.query.admission_rejections")
        .with_description("Cumulative query-worker admission rejections")
        .with_unit("{rejection}")
        .with_callback(observe(runtime, |snapshot| {
            snapshot.runtime.query_admission_rejections
        }))
        .build();
    meter
        .u64_observable_counter("cassie.query.memory_budget_rejections")
        .with_description("Terminal query failures with a typed memory budget origin")
        .with_unit("{rejection}")
        .with_callback(observe(runtime, |snapshot| {
            snapshot.query.memory_budget_rejections
        }))
        .build();
    Ok(provider)
}

fn observe(
    runtime: &Arc<RuntimeState>,
    value: fn(&RuntimeMetricsSnapshot) -> u64,
) -> impl Fn(&dyn AsyncInstrument<u64>) + Send + Sync + 'static {
    let runtime = Arc::downgrade(runtime);
    move |observer| {
        if let Some(runtime) = runtime.upgrade() {
            observer.observe(value(&runtime.snapshot()), &[]);
        }
    }
}

pub(crate) fn shutdown(provider: Option<SdkMeterProvider>) {
    if let Some(provider) = provider {
        // The pinned SDK's periodic reader bounds its shutdown wait at five
        // seconds. The meter provider's timeout argument is not forwarded.
        if provider.shutdown().is_err() {
            tracing::warn!("OTLP metrics export did not finish during shutdown");
        }
    }
}

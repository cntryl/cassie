use std::sync::Arc;
use std::time::Duration;

use cassie::runtime::{RuntimeMetricsSnapshot, RuntimeState};
use cassie::trace_context::slow_statement;
use cassie::Cassie;
use opentelemetry::metrics::{AsyncInstrument, MeterProvider as _};
use opentelemetry::KeyValue;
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

pub(crate) fn init() -> Option<SdkMeterProvider> {
    let configured =
        MetricsConfig::from_env_reader(|key| std::env::var(key).ok()).and_then(|config| {
            config
                .map(|config| build_provider(&config, EXPORT_TIMEOUT))
                .transpose()
        });
    match configured {
        Ok(provider) => {
            if let Some(provider) = &provider {
                install_host_meter(provider);
            }
            provider
        }
        Err(reason) => {
            tracing::warn!(reason, "OTLP metrics export disabled");
            None
        }
    }
}

/// Install once in the binary, before Midge attaches its native instruments.
/// The embedded library never replaces a caller's global provider.
fn install_host_meter(provider: &SdkMeterProvider) {
    opentelemetry::global::set_meter_provider(provider.clone());
    let meter = provider.meter("cassie");
    let duration = meter
        .f64_histogram("cassie.pgwire.observed_statement.duration")
        .with_description("Elapsed pgwire statement time when slow observation is enabled")
        .with_unit("ms")
        .build();
    let by_operation = meter
        .f64_histogram("cassie.pgwire.statement.duration")
        .with_description("Observed pgwire statement time by operation and available source path")
        .with_unit("ms")
        .build();
    slow_statement::install_duration_metrics(duration, by_operation);
    meter
        .u64_observable_counter("cassie.pgwire.slow_statements")
        .with_description("Completed pgwire statements at or above the slow threshold")
        .with_unit("{statement}")
        .with_callback(|observer| observer.observe(slow_statement::crossings(), &[]))
        .build();
}

fn build_provider(
    config: &MetricsConfig,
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
    Ok(SdkMeterProvider::builder()
        .with_resource(resource())
        .with_reader(reader)
        .build())
}

pub(crate) fn register_runtime(provider: &SdkMeterProvider, runtime: &Arc<RuntimeState>) {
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
}

/// Only supply gauges missing from the published meter. Each callback makes
/// at most one bounded native request and omits samples after timeout or drop.
pub(crate) fn register_storage(provider: &SdkMeterProvider, cassie: &Arc<Cassie>) {
    let meter = provider.meter("cassie");
    let runtime = Arc::downgrade(cassie.runtime());
    meter
        .u64_observable_counter("cassie.pgwire.transaction_rollbacks")
        .with_unit("{transaction}")
        .with_description("Active pgwire transactions retired by rollback")
        .with_callback(move |observer| {
            if let Some(runtime) = runtime.upgrade() {
                observer.observe(runtime.pgwire_transaction_rollbacks(), &[]);
            }
        })
        .build();
    let engine = Arc::downgrade(&cassie.midge);
    meter
        .u64_observable_gauge("cassie.storage.wal_pending_writes")
        .with_unit("{write}")
        .with_description("Pending native WAL writes")
        .with_callback(move |observer| {
            if let Some(engine) = engine.upgrade() {
                if let Ok(snapshot) = engine.native_runtime_metrics_within(EXPORT_TIMEOUT) {
                    observer.observe(
                        u64::try_from(snapshot.wal_pending_writes).unwrap_or(u64::MAX),
                        &[],
                    );
                }
            }
        })
        .build();

    if cassie.midge.native_memory_configuration().mode != "cloud" {
        return;
    }
    let engine = Arc::downgrade(&cassie.midge);
    meter
        .u64_observable_gauge("cassie.storage.hybrid_bytes")
        .with_unit("By")
        .with_description("Native hybrid local storage capacity and occupancy")
        .with_callback(move |observer| {
            let Some(storage) = engine.upgrade().and_then(|engine| {
                engine
                    .native_runtime_metrics_within(EXPORT_TIMEOUT)
                    .ok()?
                    .local_storage
            }) else {
                return;
            };
            for (state, bytes) in [
                ("capacity", storage.max_local_bytes),
                ("committed", storage.total_committed_bytes),
                ("free", storage.free_bytes),
            ] {
                observer.observe(bytes, &[KeyValue::new("state", state)]);
            }
        })
        .build();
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

//! Loopback OTLP recorder shared by the binary and library wire tests.
use super::{build_provider, log_filter, trace_layer, TraceConfig, SHUTDOWN_TIMEOUT};
use opentelemetry::trace::TracerProvider;
use opentelemetry_proto::tonic::{
    collector::trace::v1::{
        trace_service_server::{TraceService, TraceServiceServer},
        ExportTraceServiceRequest, ExportTraceServiceResponse,
    },
    trace::v1::Span,
};
use std::sync::Mutex;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};
use tracing_subscriber::prelude::*;
use url::Url;

/// Spans the current collector has received, readable while a run continues.
static RECEIVED: Mutex<Vec<Span>> = Mutex::new(Vec::new());

pub(crate) fn received_so_far() -> Vec<Span> {
    RECEIVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn received_so_far_reset() {
    RECEIVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

#[derive(Clone)]
struct Recorder;

#[tonic::async_trait]
impl TraceService for Recorder {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        RECEIVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(
                request
                    .into_inner()
                    .resource_spans
                    .into_iter()
                    .flat_map(|resource| resource.scope_spans)
                    .flat_map(|scope| scope.spans),
            );
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

pub(crate) async fn export_traces<T>(
    sample_ratio: f64,
    storage_spans: bool,
    run: impl std::future::Future<Output = T>,
) -> (Vec<Span>, T) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    received_so_far_reset();
    let collector = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(TraceServiceServer::new(Recorder))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let config = TraceConfig {
        endpoint,
        sample_ratio,
        storage_spans,
    };
    let provider = build_provider(&config).unwrap();
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::sink)
                .with_filter(log_filter()),
        )
        .with(trace_layer(
            provider.tracer("cassie-test"),
            config.storage_spans,
        ));
    // The current-thread runtime keeps the transport tasks under this subscriber.
    let _subscriber = tracing::subscriber::set_default(subscriber);

    let receipt = run.await;
    tokio::task::spawn_blocking(move || provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT))
        .await
        .unwrap()
        .unwrap();
    collector.abort();
    let spans = received_so_far();
    (spans, receipt)
}

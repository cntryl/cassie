use std::future::{self, Future};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use opentelemetry::trace::{Status, TracerProvider as _};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanExporter};
use tokio::io::AsyncWrite;
use tracing::{Instrument as _, Span};
use tracing_subscriber::prelude::*;

use super::super::writers::write_simple_query_result;
use crate::config::CassieRuntimeLimits;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;

#[test]
fn should_scope_the_response_child_to_terminal_io() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let exported = Arc::new(Mutex::new(Vec::new()));
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(Recorder(Arc::clone(&exported)))
        .build();
    let subscriber = tracing_subscriber::registry().with(
        tracing_opentelemetry::layer()
            .with_tracer(provider.tracer("response-write-test"))
            .with_location(false)
            .with_target(false)
            .with_threads(false)
            .with_tracked_inactivity(false)
            .with_error_events_to_status(false),
    );
    let result = rows();
    let mut output = FailingTerminalWrite::default();

    // Act
    let outcome = tracing::subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let statement = tracing::info_span!(target: "cassie::otel", "pgwire.simple_query");
            write_simple_query_result(&mut output, result)
                .instrument(statement)
                .await
        })
    });

    // Assert
    let error = outcome.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(error.to_string(), "injected terminal write failure");
    let statement = Some("pgwire.simple_query");
    let response = Some("pgwire.response.write");
    assert_eq!(
        output.steps,
        [
            (DeliveryStep::Write(b'T'), statement),
            (DeliveryStep::Write(b'D'), statement),
            (DeliveryStep::Write(b'D'), statement),
            (DeliveryStep::Write(b'C'), response),
        ],
    );
    let spans = exported.lock().unwrap();
    let [child, parent] = spans.as_slice() else {
        panic!("expected one statement span and one response child");
    };
    assert_eq!(child.name, "pgwire.response.write");
    assert_eq!(child.parent_span_id, parent.span_context.span_id());
    assert!(matches!(&child.status, Status::Error { description } if description.is_empty()));
    assert_eq!(child.attributes.len(), 0);
}

fn rows() -> QueryResult {
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut builder = QueryResult::try_builder(&controls).unwrap();
    builder
        .try_push_column(&ColumnMeta::from_data_type("value", &DataType::Text))
        .unwrap();
    for value in ["first", "second"] {
        builder
            .try_push_row(&[Value::String(value.into())])
            .unwrap();
    }
    builder.try_set_command("SELECT 2").unwrap();
    builder.finish().unwrap()
}

#[derive(Debug)]
struct Recorder(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Recorder {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        self.0.lock().unwrap().extend(batch);
        future::ready(Ok(()))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DeliveryStep {
    Write(u8),
}

/// Accepts every frame but the terminal `CommandComplete`.
#[derive(Default)]
struct FailingTerminalWrite {
    steps: Vec<(DeliveryStep, Option<&'static str>)>,
}

impl AsyncWrite for FailingTerminalWrite {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.steps
            .push((DeliveryStep::Write(bytes[0]), span_name()));
        if bytes[0] == b'C' {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "injected terminal write failure",
            )));
        }
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn span_name() -> Option<&'static str> {
    Span::current().metadata().map(tracing::Metadata::name)
}

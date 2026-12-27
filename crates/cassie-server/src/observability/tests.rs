use super::*;
use std::sync::{Mutex, MutexGuard};

mod export_configuration;
mod prepared_trace;
mod storage_trace;

// Tracing caches first-use callsite interest across threads. Serialize the
// transport fixtures that exercise these callsites with or without a subscriber.
static SUBSCRIBER_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn subscriber_test_lock() -> MutexGuard<'static, ()> {
    SUBSCRIBER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn should_keep_otlp_disabled_without_an_explicit_opt_in() {
    // Arrange
    let env = |key: &str| (key == "OTEL_EXPORTER_OTLP_ENDPOINT").then(|| "invalid".to_owned());

    // Act
    let config = TraceConfig::from_env_reader(env);

    // Assert
    assert!(matches!(config, Ok(None)));
}

#[test]
fn should_resolve_the_enabled_grpc_trace_configuration() {
    // Arrange
    let endpoint = "http://collector.example:4317";
    let reader = |key: &str| match key {
        "OTEL_ENABLED" => Some("true".into()),
        "OTEL_EXPORTER_OTLP_ENDPOINT" => Some(endpoint.into()),
        "CASSIE_OTEL_SAMPLE_RATIO" => Some("0.25".into()),
        _ => None,
    };

    // Act
    let config = TraceConfig::from_env_reader(reader).unwrap().unwrap();

    // Assert
    assert_eq!(config.endpoint.as_str(), format!("{endpoint}/"));
    assert_eq!(config.sample_ratio.to_bits(), 0.25_f64.to_bits());
}

#[test]
fn should_reject_an_endpoint_with_a_credential_or_non_grpc_path() {
    // Arrange
    let endpoints = [
        "https://user:example@collector.example",
        "https://collector.example/v1/traces",
        "https://collector.example?access_token=example",
        "ftp://collector.example",
    ];

    // Act
    let results = endpoints.map(|endpoint| {
        TraceConfig::from_env_reader(|key| match key {
            "OTEL_ENABLED" => Some("true".into()),
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some(endpoint.into()),
            _ => None,
        })
    });

    // Assert
    assert!(results.iter().all(Result::is_err));
}

#[test]
fn should_keep_otel_only_spans_disabled_under_the_normal_log_subscriber() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let subscriber = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(log_filter()));

    // Act
    let (trace_disabled, normal_disabled) = tracing::subscriber::with_default(subscriber, || {
        (
            tracing::info_span!(target: "cassie::otel", "rest.request").is_disabled(),
            tracing::info_span!(target: "cassie-test", "normal").is_disabled(),
        )
    });

    // Assert
    assert!(trace_disabled);
    assert!(!normal_disabled);
}

use cassie::shutdown::Shutdown;
use opentelemetry_proto::tonic::{
    collector::trace::v1::{
        trace_service_server::{TraceService, TraceServiceServer},
        ExportTraceServiceRequest, ExportTraceServiceResponse,
    },
    common::v1::any_value::Value as AttributeValue,
    trace::v1::{status::StatusCode, Span},
};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_postgres::error::SqlState;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

const CLIENT_TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
const CLIENT_TRACE_ID: [u8; 16] = 0x0af7_6519_16cd_43dd_8448_eb21_1c80_319c_u128.to_be_bytes();
const CLIENT_SPAN_ID: [u8; 8] = 0xb7ad_6b71_6920_3331_u64.to_be_bytes();
const IGNORED_TRACEPARENT: &str = "00-50731188d1d29b09c0ad2da22cbd55a8-00f067aa0ba902b7-01";

/// Spans the current collector has received, readable while a run continues.
static RECEIVED: Mutex<Vec<Span>> = Mutex::new(Vec::new());

fn received_so_far() -> Vec<Span> {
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

#[test]
fn should_export_only_allowlisted_transport_trace_data() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Act
    let (exports, wire_errors) =
        runtime.block_on(export_transport_traces(drive_database_transports()));

    // Assert
    let diagnostic = format!("{exports:?}");
    let (responses, exports): (Vec<_>, Vec<_>) = exports
        .into_iter()
        .partition(|span| span.name == "pgwire.response.write");
    assert_eq!(responses.len(), 9);
    assert!(responses.iter().all(|span| span.attributes.is_empty()));
    assert_eq!(exports.len(), 13, "collector span census: {:?}", {
        exports
            .iter()
            .map(|span| {
                (
                    span.name.as_str(),
                    span.status.as_ref().map(|status| status.code),
                )
            })
            .collect::<Vec<_>>()
    });
    assert!(!diagnostic.contains("private_trace_fixture"));
    assert!(!diagnostic.contains(CLIENT_TRACEPARENT));
    assert!(!diagnostic.contains(IGNORED_TRACEPARENT));
    assert!(!diagnostic.contains("generate_series"));
    assert!(!diagnostic.contains("query result row limit exceeded"));
    assert!(!diagnostic.contains("division by zero"));
    let rest = exports
        .iter()
        .find(|span| span.name == "rest.request")
        .unwrap();
    let mut keys = rest
        .attributes
        .iter()
        .map(|attribute| attribute.key.as_str())
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(keys, ["http.request.method", "http.response.status_code"]);
    let joined = exports
        .iter()
        .filter(|span| span.trace_id == CLIENT_TRACE_ID)
        .collect::<Vec<_>>();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].name, "pgwire.simple_query");
    assert_eq!(joined[0].parent_span_id, CLIENT_SPAN_ID);
    let independent = exports
        .iter()
        .filter(|span| span.name.starts_with("pgwire.") && span.trace_id != CLIENT_TRACE_ID)
        .collect::<Vec<_>>();
    assert_eq!(independent.len(), 11);
    assert!(independent.iter().any(|span| span.name == "pgwire.execute"));
    assert!(independent
        .iter()
        .all(|span| span.parent_span_id.is_empty()));
    assert_eq!(
        independent
            .iter()
            .map(|span| &span.trace_id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        independent.len(),
    );
    assert_pgwire_error_attributes(&exports, wire_errors);
}

fn assert_pgwire_error_attributes(
    exports: &[Span],
    [simple_limit, execute_limit, divide]: [SqlState; 3],
) {
    assert_eq!(simple_limit.code(), "54000");
    assert_eq!(execute_limit.code(), "54000");
    assert_eq!(divide.code(), "22012");
    let simple = "pgwire.simple_query";
    let execute = "pgwire.execute";
    let expected = [
        (simple, None),
        (simple, None),
        (simple, None),
        (simple, None),
        (simple, None),
        (execute, None),
        (simple, Some(simple_limit.code())),
        (simple, None),
        (execute, Some(execute_limit.code())),
        (execute, None),
        (execute, Some(divide.code())),
        (execute, None),
    ];
    let pgwire = exports
        .iter()
        .filter(|span| span.name.starts_with("pgwire."))
        .collect::<Vec<_>>();
    assert_eq!(pgwire.len(), expected.len());
    for (span, (operation, wire_code)) in pgwire.into_iter().zip(expected) {
        assert_eq!(span.name, operation);
        let failed =
            span.status.as_ref().map(|status| status.code) == Some(StatusCode::Error as i32);
        assert_eq!(failed, wire_code.is_some(), "{operation}");
        assert_statement_attributes(span, "SELECT", wire_code);
    }
}

fn text_attributes(span: &Span) -> Vec<(&str, &str)> {
    let mut attributes = span
        .attributes
        .iter()
        .map(|attribute| {
            let value = attribute
                .value
                .as_ref()
                .and_then(|value| value.value.as_ref());
            let Some(AttributeValue::StringValue(value)) = value else {
                panic!("{} attribute {} is not text", span.name, attribute.key);
            };
            (attribute.key.as_str(), value.as_str())
        })
        .collect::<Vec<_>>();
    attributes.sort_unstable();
    attributes
}

/// The complete attribute set of a statement span.
fn assert_statement_attributes(span: &Span, operation: &str, sqlstate: Option<&str>) {
    let mut expected = vec![("db.operation.name", operation)];
    if let Some(sqlstate) = sqlstate {
        expected.push(("db.response.status_code", sqlstate));
    }
    expected.push(("db.system.name", "cassie"));
    assert_eq!(text_attributes(span), expected, "{}", span.name);
}

/// Exports the statement spans of `run`, with storage spans left out so that
/// census assertions count statements only.
async fn export_transport_traces<T>(run: impl std::future::Future<Output = T>) -> (Vec<Span>, T) {
    export_traces(1.0, false, run).await
}

async fn export_traces<T>(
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
    let provider = build_provider(&TraceConfig {
        endpoint,
        sample_ratio,
        storage_spans,
    })
    .unwrap();
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::sink)
                .with_filter(log_filter()),
        )
        .with(trace_layer(provider.tracer("cassie-test"), storage_spans));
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

async fn drive_database_transports() -> [SqlState; 3] {
    use cassie::{Cassie, CassieRuntimeConfig};

    let mut config = CassieRuntimeConfig {
        password: uuid::Uuid::new_v4().to_string(),
        ..CassieRuntimeConfig::default()
    };
    config.limits.max_result_rows = 2;
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
    cassie.startup().unwrap();
    let shutdown = Arc::new(Shutdown::new());
    let rest = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rest_address = rest.local_addr().unwrap();
    let rest_server = tokio::spawn(cassie::rest::router::run_with_listener_and_shutdown(
        rest,
        cassie.as_ref().clone(),
        Arc::clone(&shutdown),
    ));
    let pgwire = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pgwire_port = pgwire.local_addr().unwrap().port();
    let pgwire_server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
        pgwire,
        Arc::clone(&cassie),
        config.clone(),
        Arc::clone(&shutdown),
    ));

    tracing::info!(target: "test", "private_trace_fixture");
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .get(format!(
            "http://{rest_address}/health?private_trace_fixture"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let (client, connection) = tokio_postgres::Config::new()
        .host("127.0.0.1")
        .port(pgwire_port)
        .user("root")
        .dbname("postgres")
        .password(config.password)
        .connect_timeout(Duration::from_secs(3))
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    let leading = format!(" /*traceparent='{CLIENT_TRACEPARENT}'*/ SELECT 'private_trace_fixture'");
    let misplaced =
        format!("SELECT 'private_trace_fixture' /*traceparent='{IGNORED_TRACEPARENT}'*/");
    for sql in [
        leading.as_str(),
        "SELECT 'private_trace_fixture'",
        &misplaced,
    ] {
        let result = client.simple_query(sql).await.unwrap();
        assert_eq!(scalar_rows(&result), ["private_trace_fixture"]);
    }
    let batch = client
        .simple_query(&format!(
            "/*traceparent='{IGNORED_TRACEPARENT}'*/ SELECT 1; SELECT 2"
        ))
        .await
        .unwrap();
    assert_eq!(scalar_rows(&batch), ["1", "2"]);
    let prepared = client
        .query("SELECT $1::text", &[&"private_trace_fixture"])
        .await
        .unwrap();
    assert_eq!(prepared[0].get::<_, String>(0), "private_trace_fixture");
    let wire_errors = drive_pgwire_execution_failures(&client).await;
    drop(client);
    connection.await.unwrap().unwrap();
    shutdown.request();
    rest_server.await.unwrap().unwrap();
    pgwire_server.await.unwrap().unwrap();
    wire_errors
}

async fn drive_pgwire_execution_failures(client: &tokio_postgres::Client) -> [SqlState; 3] {
    let over_limit = "SELECT n FROM generate_series(1, 3) AS private_trace_fixture(n)";
    let simple = client.simple_query(over_limit).await.unwrap_err();
    assert_eq!(
        simple.as_db_error().unwrap().message(),
        "query result row limit exceeded"
    );
    let recovered = client.simple_query("SELECT 42").await.unwrap();
    assert_eq!(scalar_rows(&recovered), ["42"]);

    let prepared = client.prepare(over_limit).await.unwrap();
    let extended = client.query(&prepared, &[]).await.unwrap_err();
    let recovered = client.query_one("SELECT 43::int4", &[]).await.unwrap();
    assert_eq!(recovered.get::<_, i32>(0), 43);

    let prepared = client
        .prepare("SELECT 1 / n FROM generate_series(0, 0) AS private_trace_fixture(n)")
        .await
        .unwrap();
    let divide = client.query(&prepared, &[]).await.unwrap_err();
    assert_eq!(divide.as_db_error().unwrap().message(), "division by zero");
    let recovered = client.query_one("SELECT 44::int4", &[]).await.unwrap();
    assert_eq!(recovered.get::<_, i32>(0), 44);

    [
        simple.code().unwrap().clone(),
        extended.code().unwrap().clone(),
        divide.code().unwrap().clone(),
    ]
}

fn scalar_rows(result: &[tokio_postgres::SimpleQueryMessage]) -> Vec<&str> {
    result
        .iter()
        .filter_map(|message| match message {
            tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
            _ => None,
        })
        .collect()
}

#[test]
fn should_bound_shutdown_when_the_collector_does_not_respond() {
    use opentelemetry::trace::{Span as _, Tracer as _};

    // Arrange
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let provider = build_provider(&TraceConfig {
            endpoint,
            sample_ratio: 1.0,
            storage_spans: true,
        })
        .unwrap();
        provider.tracer("cassie-test").start("pending").end();

        // Act
        let complete = tokio::time::timeout(
            SHUTDOWN_TIMEOUT + Duration::from_secs(2),
            tokio::task::spawn_blocking(move || shutdown(Some(provider))),
        )
        .await;

        // Assert
        assert!(matches!(complete, Ok(Ok(()))));
    });
}

/// Refs #1614.
#[test]
fn should_export_a_linked_slow_root_at_zero_sampling_ratio() {
    use opentelemetry::trace::TraceContextExt as _;
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;

    // Arrange
    let _lock = subscriber_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("loopback collector runtime");

    // Act
    let (spans, original_ids) = runtime.block_on(export_traces(0.0, false, async {
        let statement = tracing::info_span!(
            target: "cassie::otel", parent: None, "pgwire.simple_query"
        );
        let context = statement.context();
        let original = context.span();
        let original_context = original.span_context();
        assert!(original_context.is_valid());
        assert!(!original_context.is_sampled());
        let diagnostic = tracing::info_span!(
            target: "cassie::otel", parent: None, "cassie.pgwire.slow_statement"
        );
        diagnostic.add_link(original_context.clone());
        finish_span(diagnostic);
        let ids = (
            original_context.trace_id().to_bytes(),
            original_context.span_id().to_bytes(),
        );
        finish_span(statement);
        ids
    }));

    // Assert
    assert_eq!(spans.len(), 1, "{spans:?}");
    let root = &spans[0];
    assert_eq!(root.name, slow_statement::ROOT_NAME);
    assert_eq!(root.parent_span_id, [] as [u8; 0]);
    let [link] = root.links.as_slice() else {
        panic!("expected one link to the statement");
    };
    assert_eq!(link.trace_id, original_ids.0);
    assert_eq!(link.span_id, original_ids.1);
}

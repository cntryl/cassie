use std::collections::BTreeMap;
use std::time::Instant;

use cassie::{shutdown::Shutdown, Cassie, CassieRuntimeConfig};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::{
        metrics_service_server::{MetricsService, MetricsServiceServer},
        ExportMetricsServiceRequest, ExportMetricsServiceResponse,
    },
    metrics::v1::{metric::Data, number_data_point::Value, AggregationTemporality},
};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

use super::super::tests::subscriber_test_lock;
use super::{shutdown, MetricsConfig, EXPORT_TIMEOUT};
use std::sync::Arc;
use std::time::Duration;

fn build_provider(
    config: &MetricsConfig,
    runtime: &Arc<cassie::runtime::RuntimeState>,
    timeout: Duration,
) -> Result<opentelemetry_sdk::metrics::SdkMeterProvider, &'static str> {
    let provider = super::build_provider(config, timeout)?;
    super::register_runtime(&provider, runtime);
    Ok(provider)
}

/// Refs #1614. Only a dedicated process can install the global meter before
/// opening the engine without affecting unrelated embedded test instances.
#[test]
fn should_export_native_meter_data_given_a_live_pgwire_write() {
    const CHILD: &str = "CASSIE_TEST_NATIVE_METER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let (_, module) = module_path!().split_once("::").unwrap();
        let name = format!("{module}::should_export_native_meter_data_given_a_live_pgwire_write");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(&name)
            .env(CHILD, "1")
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && output.contains("1 passed"),
            "{output}"
        );
        return;
    }

    runtime().block_on(async {
        // Arrange
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = metrics_config(&listener);
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let collector = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(MetricsServiceServer::new(Recorder(sender)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        let provider = super::build_provider(&config, EXPORT_TIMEOUT).unwrap();
        super::install_host_meter(&provider);
        let (cassie, config) = database();
        super::register_runtime(&provider, cassie.runtime());
        super::register_storage(&provider, &cassie);
        let pgwire = Pgwire::new(cassie, config).await;

        // Act
        pgwire
            .client
            .batch_execute(concat!(
                "CREATE TABLE private_native_metrics (id INT PRIMARY KEY, value TEXT); ",
                "INSERT INTO private_native_metrics VALUES (1, 'private_metric_payload')",
            ))
            .await
            .unwrap();
        for sql in ["BEGIN", "ROLLBACK", "BEGIN", "COMMIT"] {
            pgwire.client.batch_execute(sql).await.unwrap();
        }
        let flush = provider.clone();
        tokio::time::timeout(
            Duration::from_secs(6),
            tokio::task::spawn_blocking(move || flush.force_flush()),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let receipt = tokio::time::timeout(Duration::from_secs(3), receiver.recv())
            .await
            .unwrap()
            .unwrap();

        // Assert
        let scopes = &receipt.resource_metrics[0].scope_metrics;
        let native = scopes
            .iter()
            .find(|scope| {
                scope
                    .scope
                    .as_ref()
                    .is_some_and(|id| id.name == "cntryl-midge")
            })
            .expect("engine meter");
        for name in [
            "midge.write.stalls",
            "midge.transaction.conflicts",
            "midge.memory.limit",
            "midge.memory.usage",
        ] {
            assert!(
                native.metrics.iter().any(|metric| metric.name == name),
                "{name}"
            );
        }
        let commits = native
            .metrics
            .iter()
            .find(|metric| metric.name == "midge.commit.duration")
            .expect("commit duration");
        let Some(Data::Histogram(commit)) = &commits.data else {
            panic!("expected a native histogram");
        };
        assert!(commit.data_points.iter().any(|point| point.count > 0));
        let host = scopes
            .iter()
            .find(|scope| scope.scope.as_ref().is_some_and(|id| id.name == "cassie"))
            .unwrap();
        assert!(host
            .metrics
            .iter()
            .any(|metric| metric.name == "cassie.storage.wal_pending_writes"));
        assert!(!host
            .metrics
            .iter()
            .any(|metric| metric.name == "cassie.storage.hybrid_bytes"));
        let abort = host
            .metrics
            .iter()
            .find(|metric| metric.name == "cassie.pgwire.transaction_rollbacks")
            .unwrap();
        let Some(Data::Sum(rollbacks)) = &abort.data else {
            panic!("expected a rollback counter");
        };
        assert!(rollbacks.is_monotonic);
        assert_eq!(rollbacks.data_points[0].value, Some(Value::AsInt(1)));
        let diagnostic = format!("{receipt:?}");
        for secret in [
            "private_native_metrics",
            "private_metric_payload",
            "private_metrics_fixture",
        ] {
            assert!(!diagnostic.contains(secret));
        }
        pgwire.stop().await;
        tokio::task::spawn_blocking(move || shutdown(Some(provider)))
            .await
            .unwrap();
        collector.abort();
    });
}

#[test]
fn should_use_the_signal_specific_metrics_endpoint() {
    // Arrange
    let reader = |key: &str| match key {
        "OTEL_ENABLED" => Some("true".to_owned()),
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT" => Some("http://metrics.example:4317".to_owned()),
        "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://shared.example:4317".to_owned()),
        _ => None,
    };

    // Act
    let metrics = MetricsConfig::from_env_reader(reader).unwrap().unwrap();
    let shared = MetricsConfig::from_env_reader(|key| {
        (key != "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT")
            .then(|| reader(key))
            .flatten()
    })
    .unwrap()
    .unwrap();

    // Assert
    assert_eq!(metrics.endpoint.as_str(), "http://metrics.example:4317/");
    assert_eq!(shared.endpoint.as_str(), "http://shared.example:4317/");
}

#[test]
fn should_require_an_enabled_exporter_with_a_valid_metrics_origin() {
    // Arrange
    let endpoint = "https://secret:private@collector.example/otlp";
    let reader = |key: &str, enabled: bool| match key {
        "OTEL_ENABLED" if enabled => Some("true".to_owned()),
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT" => Some(endpoint.to_owned()),
        _ => None,
    };

    // Act
    let disabled = MetricsConfig::from_env_reader(|key| reader(key, false));
    let invalid = MetricsConfig::from_env_reader(|key| reader(key, true));

    // Assert
    assert!(matches!(disabled, Ok(None)));
    assert!(matches!(
        invalid,
        Err("OTLP endpoint must be an HTTP(S) gRPC origin")
    ));
}

#[test]
fn should_export_allowlisted_runtime_metrics_while_pgwire_is_live() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    runtime().block_on(async {
        let collector = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = metrics_config(&collector);
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let server = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(MetricsServiceServer::new(Recorder(sender)))
                .serve_with_incoming(TcpListenerStream::new(collector)),
        );
        let (cassie, pgwire_config) = database();
        let provider = build_provider(&config, cassie.runtime(), EXPORT_TIMEOUT).unwrap();
        let pgwire = Pgwire::new(cassie, pgwire_config).await;
        let runtime = pgwire.cassie.runtime();
        let weak = Arc::downgrade(runtime);
        let guard = runtime.try_begin_running_query().unwrap();
        assert!(runtime.try_begin_running_query().is_none());
        let controls = runtime.query_controls(Instant::now());
        let memory = controls.reserve_query_memory(4096).unwrap();
        runtime.record_query_memory(&controls);

        // Act
        let flush = provider.clone();
        tokio::time::timeout(
            Duration::from_secs(6),
            tokio::task::spawn_blocking(move || flush.force_flush()),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let receipt = tokio::time::timeout(Duration::from_secs(3), receiver.recv())
            .await
            .unwrap()
            .unwrap();

        // Assert
        assert_exported_samples(&receipt);
        drop(memory);
        drop(guard);
        pgwire.stop().await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while weak.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("metrics must not retain runtime state");
        tokio::task::spawn_blocking(move || shutdown(Some(provider)))
            .await
            .unwrap();
        server.abort();
    });
}

/// Refs #1614.
#[test]
fn should_count_only_the_terminal_pgwire_memory_refusal_in_otlp() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    runtime().block_on(async {
        let collector = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let metrics = metrics_config(&collector);
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let server = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(MetricsServiceServer::new(Recorder(sender)))
                .serve_with_incoming(TcpListenerStream::new(collector)),
        );
        let mut config = CassieRuntimeConfig {
            password: "private_metrics_fixture".to_owned(),
            ..CassieRuntimeConfig::default()
        };
        config.limits.max_result_rows = 2;
        config.limits.query_memory_budget_bytes = 256 * 1024;
        let pgwire = Pgwire::new(
            Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap()),
            config,
        )
        .await;
        pgwire
            .client
            .batch_execute(concat!(
                "CREATE TABLE private_metrics_heap (payload TEXT, lane_blocker JSONB) USING heap; ",
                "CREATE VIEW private_metrics_view AS SELECT payload, lane_blocker FROM private_metrics_heap",
            ))
            .await
            .unwrap();
        pgwire
            .cassie
            .midge
            .put_documents(
                &cassie::catalog::canonical_relation_name(
                    "postgres",
                    "public",
                    "private_metrics_heap",
                ),
                vec![(
                    Some("seed".to_owned()),
                    serde_json::json!({
                        "payload": "secret_payload".repeat(32 * 1024),
                        "lane_blocker": {"present": true},
                    }),
                )],
            )
            .unwrap();
        let provider = build_provider(&metrics, pgwire.cassie.runtime(), EXPORT_TIMEOUT).unwrap();
        let row_cap = "SELECT n FROM generate_series(1, 3) AS series(n)";

        // Act
        assert_simple_query_limit(&pgwire.client, row_cap, "query result row limit").await;
        let before = flush_heap_memory_count(&provider, &mut receiver).await;
        assert_simple_query_limit(
            &pgwire.client,
            "SELECT payload, lane_blocker FROM private_metrics_view",
            "query memory budget exceeded",
        )
        .await;
        let outside_scope = flush_heap_memory_count(&provider, &mut receiver).await;
        assert_simple_query_limit(
            &pgwire.client,
            "SELECT payload, lane_blocker FROM private_metrics_heap",
            "query memory budget exceeded",
        )
        .await;
        let refused = flush_heap_memory_count(&provider, &mut receiver).await;
        assert_simple_query_limit(&pgwire.client, row_cap, "query result row limit").await;
        let after = flush_heap_memory_count(&provider, &mut receiver).await;

        // Assert
        assert_eq!([before, outside_scope, refused, after], [0, 0, 1, 1]);
        pgwire.stop().await;
        tokio::task::spawn_blocking(move || shutdown(Some(provider)))
            .await
            .unwrap();
        server.abort();
    });
}

async fn assert_simple_query_limit(
    client: &tokio_postgres::Client,
    sql: &str,
    expected_message: &str,
) {
    let error = client.simple_query(sql).await.expect_err("resource limit");
    let error = error.as_db_error().expect("wire database error");
    assert_eq!(error.code().code(), "54000");
    assert!(error.message().starts_with(expected_message), "{error}");
}

async fn flush_heap_memory_count(
    provider: &opentelemetry_sdk::metrics::SdkMeterProvider,
    receiver: &mut mpsc::UnboundedReceiver<ExportMetricsServiceRequest>,
) -> i64 {
    let provider = provider.clone();
    tokio::time::timeout(
        Duration::from_secs(6),
        tokio::task::spawn_blocking(move || provider.force_flush()),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    let receipt = tokio::time::timeout(Duration::from_secs(3), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!format!("{receipt:?}").contains("private_metrics_heap"));
    assert!(!format!("{receipt:?}").contains("private_metrics_view"));
    assert!(!format!("{receipt:?}").contains("secret_payload"));
    let metric = receipt
        .resource_metrics
        .iter()
        .flat_map(|resource| &resource.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .find(|metric| metric.name == "cassie.query.memory_budget_rejections")
        .expect("terminal memory rejection metric");
    let Some(Data::Sum(sum)) = &metric.data else {
        panic!("expected a cumulative sum");
    };
    assert!(sum.is_monotonic);
    assert_eq!(
        sum.aggregation_temporality,
        AggregationTemporality::Cumulative as i32
    );
    let [point] = sum.data_points.as_slice() else {
        panic!("expected one memory rejection series");
    };
    assert_eq!(point.attributes, [] as [_; 0]);
    let Some(Value::AsInt(count)) = point.value else {
        panic!("expected an integer count");
    };
    count
}

#[test]
fn should_serve_pgwire_before_a_metrics_collector_responds() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    runtime().block_on(async {
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (cassie, pgwire_config) = database();
        let provider = build_provider(
            &metrics_config(&silent),
            cassie.runtime(),
            Duration::from_secs(30),
        )
        .unwrap();
        let (observed, mut arrived) = mpsc::unbounded_channel();
        let (release, hold) = watch::channel(false);
        let collector = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(MetricsServiceServer::new(SilentRecorder { observed, hold }))
                .serve_with_incoming(TcpListenerStream::new(silent)),
        );
        let pgwire = Pgwire::new(cassie, pgwire_config).await;
        let flushing = provider.clone();
        let flush = tokio::task::spawn_blocking(move || flushing.force_flush());
        tokio::time::timeout(Duration::from_secs(3), arrived.recv())
            .await
            .expect("collector received the export")
            .expect("collector is live");

        // Act
        let rows = tokio::time::timeout(
            Duration::from_secs(3),
            pgwire.client.query("SELECT 42::int", &[]),
        )
        .await
        .expect("query completed while the collector held the export")
        .unwrap();
        let export_pending = !flush.is_finished();
        let stopped = tokio::time::timeout(
            Duration::from_secs(6),
            tokio::task::spawn_blocking(move || shutdown(Some(provider))),
        )
        .await
        .unwrap();
        let export_pending_at_shutdown = !flush.is_finished();
        release.send_replace(true);
        tokio::time::timeout(Duration::from_secs(3), flush)
            .await
            .unwrap()
            .unwrap()
            .unwrap();

        // Assert
        assert_eq!(rows[0].get::<_, i32>(0), 42);
        assert!(export_pending);
        assert!(export_pending_at_shutdown);
        assert!(stopped.is_ok());
        pgwire.stop().await;
        collector.abort();
    });
}

fn assert_exported_samples(receipt: &ExportMetricsServiceRequest) {
    assert_eq!(receipt.resource_metrics.len(), 1);
    let resource_metrics = &receipt.resource_metrics[0];
    let mut keys = resource_metrics
        .resource
        .as_ref()
        .unwrap()
        .attributes
        .iter()
        .map(|attribute| attribute.key.as_str())
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["service.instance.id", "service.name", "service.version"]
    );
    let mut values = BTreeMap::new();
    let mut has_admission_sum = false;
    for metric in resource_metrics
        .scope_metrics
        .iter()
        .flat_map(|scope| &scope.metrics)
    {
        if metric.name == "cassie.pgwire.active_sessions" {
            assert_eq!(
                metric.description,
                "Active admitted pgwire connection handlers including startup and authentication"
            );
        }
        let points = match metric.data.as_ref().unwrap() {
            Data::Gauge(gauge) => &gauge.data_points,
            Data::Sum(sum) => {
                assert!(matches!(
                    metric.name.as_str(),
                    "cassie.query.admission_rejections" | "cassie.query.memory_budget_rejections"
                ));
                assert!(sum.is_monotonic);
                has_admission_sum |= metric.name == "cassie.query.admission_rejections";
                assert_eq!(
                    sum.aggregation_temporality,
                    AggregationTemporality::Cumulative as i32
                );
                &sum.data_points
            }
            _ => panic!("unexpected metric data kind"),
        };
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].attributes.len(), 0);
        let Some(Value::AsInt(value)) = points[0].value else {
            panic!("expected an integer point");
        };
        assert!(values.insert(metric.name.as_str(), value).is_none());
    }
    assert!(has_admission_sum);
    assert_eq!(
        values,
        BTreeMap::from([
            ("cassie.pgwire.active_sessions", 1),
            ("cassie.query.active", 1),
            ("cassie.query.accounted_memory", 4096),
            ("cassie.query.admission_rejections", 1),
            ("cassie.query.memory_budget_rejections", 0),
        ])
    );
    assert!(!format!("{receipt:?}").contains("private_metrics_fixture"));
}

#[derive(Clone)]
struct SilentRecorder {
    observed: mpsc::UnboundedSender<()>,
    hold: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl MetricsService for SilentRecorder {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        assert_ne!(request.into_inner().resource_metrics.len(), 0);
        self.observed
            .send(())
            .map_err(|_| Status::unavailable("collector test receiver closed"))?;
        let mut hold = self.hold.clone();
        let _ = hold.wait_for(|released| *released).await;
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

fn metrics_config(collector: &TcpListener) -> MetricsConfig {
    let endpoint = format!("http://{}", collector.local_addr().unwrap());
    MetricsConfig::from_env_reader(|key| match key {
        "OTEL_ENABLED" => Some("true".to_owned()),
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT" => Some(endpoint.clone()),
        _ => None,
    })
    .unwrap()
    .unwrap()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[derive(Clone)]
struct Recorder(mpsc::UnboundedSender<ExportMetricsServiceRequest>);

#[tonic::async_trait]
impl MetricsService for Recorder {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        self.0
            .send(request.into_inner())
            .map_err(|_| Status::unavailable("collector test receiver closed"))?;
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

struct Pgwire {
    cassie: Arc<Cassie>,
    client: tokio_postgres::Client,
    connection: tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    shutdown: Arc<Shutdown>,
    server: tokio::task::JoinHandle<Result<(), cassie::CassieError>>,
}

impl Pgwire {
    async fn new(cassie: Arc<Cassie>, config: CassieRuntimeConfig) -> Self {
        cassie.startup().unwrap();
        let shutdown = Arc::new(Shutdown::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config.clone(),
            Arc::clone(&shutdown),
        ));
        let (client, socket) = tokio_postgres::Config::new()
            .host("127.0.0.1")
            .port(address.port())
            .user("root")
            .dbname("postgres")
            .password(config.password)
            .connect_timeout(Duration::from_secs(3))
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap();
        let connection = tokio::spawn(socket);
        let rows = client
            .query("SELECT 'private_metrics_fixture'::text", &[])
            .await
            .unwrap();
        assert_eq!(rows[0].get::<_, String>(0), "private_metrics_fixture");
        Self {
            cassie,
            client,
            connection,
            shutdown,
            server,
        }
    }

    async fn stop(self) {
        drop(self.client);
        self.connection.await.unwrap().unwrap();
        self.shutdown.request();
        self.server.await.unwrap().unwrap();
        self.cassie.shutdown();
    }
}

fn database() -> (Arc<Cassie>, CassieRuntimeConfig) {
    let mut config = CassieRuntimeConfig {
        password: "private_metrics_fixture".to_owned(),
        ..CassieRuntimeConfig::default()
    };
    config.limits.max_query_workers = 1;
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
    (cassie, config)
}

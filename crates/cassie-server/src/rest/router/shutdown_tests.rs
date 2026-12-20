use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::SendRequest;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::request_execution::lifecycle_test_hooks::{arm, observe_connection_close, Probe};
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::midge::adapter::PublicationControlScope;
use crate::shutdown::Shutdown;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::NativePublicationControlScope;

#[test]
fn should_exit_rest_listener_when_shutdown_was_requested_before_serving() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            let cassie = Cassie::new_in_memory_with_config(config).unwrap();
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let shutdown = Arc::new(Shutdown::new());
            shutdown.request();

            // Act
            let outcome = tokio::time::timeout(
                Duration::from_secs(30),
                super::run_with_listener_and_shutdown(listener, cassie, shutdown),
            )
            .await;

            // Assert
            assert!(
                outcome.is_ok(),
                "listener missed the earlier shutdown request"
            );
            assert!(outcome.unwrap().is_ok());
        });
}

const HANG_GUARD: Duration = Duration::from_secs(10);
const INSERT: &str = "INSERT INTO rest_lifecycle_rows VALUES (1)";

fn past_instant(now: Instant, age: Duration) -> Instant {
    now.checked_sub(age)
        .expect("fixture deadline is representable")
}

struct BoundRest {
    cassie: Cassie,
    shutdown: Arc<Shutdown>,
    server: JoinHandle<Result<(), CassieError>>,
    address: SocketAddr,
    cookie: String,
}

impl BoundRest {
    async fn start() -> Self {
        let password = uuid::Uuid::new_v4().to_string();
        let mut config = CassieRuntimeConfig {
            password: password.clone(),
            ..CassieRuntimeConfig::default()
        };
        config.limits.rest_max_blocking_workers = 1;
        let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE rest_lifecycle_rows (value INT)",
                vec![],
            )
            .expect("create rows");
        let (token, _) = crate::app::network_sessions::login(
            &cassie,
            "root",
            Some(&password),
            Ipv4Addr::LOCALHOST.into(),
        )
        .expect("fixture HTTP credentials");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(Shutdown::new());
        let server = tokio::spawn(super::run_with_listener_and_shutdown(
            listener,
            cassie.clone(),
            Arc::clone(&shutdown),
        ));
        Self {
            cassie,
            shutdown,
            server,
            address,
            cookie: format!("cassie_session={token}"),
        }
    }

    async fn client(&self) -> SendRequest<Full<Bytes>> {
        let stream = TcpStream::connect(self.address).await.unwrap();
        let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(async move { drop(connection.await) });
        sender
    }

    async fn start_insert(&self) -> JoinHandle<StatusCode> {
        let mut sender = self.client().await;
        let request = Request::post("/api/v1/admin/query/execute")
            .header("host", self.address.to_string())
            .header("content-type", "application/json")
            .header("cookie", &self.cookie)
            .body(Full::new(Bytes::from(
                serde_json::json!({
                    "database": "postgres",
                    "sql": INSERT,
                })
                .to_string(),
            )))
            .unwrap();
        tokio::spawn(async move {
            let response = sender.send_request(request).await.expect("query response");
            let status = response.status();
            let _ = response.into_body().collect().await.expect("response body");
            status
        })
    }

    async fn start_registered_insert(&self, id: uuid::Uuid) -> TcpStream {
        let body = serde_json::json!({
            "database": "postgres",
            "operation_id": id,
            "sql": INSERT,
        })
        .to_string();
        let request = format!(
            "POST /api/v1/admin/query/execute HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.address,
            self.cookie,
            body.len(),
        );
        let mut client = TcpStream::connect(self.address).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        client
    }

    fn rows(&self) -> usize {
        self.cassie
            .execute_sql(
                &self.cassie.create_session("root", None),
                "SELECT value FROM rest_lifecycle_rows",
                vec![],
            )
            .unwrap()
            .rows()
            .len()
    }

    async fn stop(self) {
        self.shutdown.request();
        within(self.server).await.unwrap().unwrap();
    }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future)
        .await
        .expect("lifecycle test boundary did not complete")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn worker_pause() -> (
    impl FnOnce(&QueryCancellationHandle) + Send + 'static,
    oneshot::Receiver<QueryCancellationHandle>,
    mpsc::SyncSender<()>,
) {
    let (entered, observed) = oneshot::channel();
    let (release, resume) = mpsc::sync_channel(1);
    let pause = move |cancellation: &QueryCancellationHandle| {
        entered
            .send(cancellation.clone())
            .expect("observe admitted worker");
        resume
            .recv_timeout(HANG_GUARD)
            .expect("release admitted worker");
    };
    (pause, observed, release)
}

fn health_request() -> Request<Full<Bytes>> {
    Request::get("/health")
        .header("host", "localhost")
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[test]
fn should_retire_an_accepted_rest_keep_alive_connection_on_shutdown() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let mut client = fixture.client().await;
        let health = within(client.send_request(health_request())).await.unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        let _ = health.into_body().collect().await.unwrap();

        // Act
        fixture.stop().await;
        let after = within(client.send_request(health_request())).await;
        let status = after.map(|response| response.status()).ok();

        // Assert
        assert_ne!(status, Some(StatusCode::OK));
    });
}

#[test]
fn should_keep_the_rest_listener_owned_until_admitted_work_finishes() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (pause, observed, release) = worker_pause();
        arm(Probe {
            after: Some(Box::new(pause)),
            ..Probe::default()
        });
        let request = fixture.start_insert().await;
        let _ = within(observed).await.unwrap();

        // Act
        fixture.shutdown.request();
        within(async {
            while TcpStream::connect(fixture.address).await.is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let retained = !fixture.server.is_finished();
        let worker_held = fixture.cassie.runtime().try_begin_rest_worker().is_none();
        release.send(()).unwrap();
        let status = within(request).await.unwrap();
        let worker_released = fixture.cassie.runtime().try_begin_rest_worker().is_some();
        let rows = fixture.rows();
        fixture.stop().await;

        // Assert
        assert!(worker_held);
        assert!(worker_released);
        assert!(
            retained,
            "the listener returned while its admitted worker was held"
        );
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rows, 1);
    });
}

#[test]
fn should_retain_listener_cleanup_after_a_rest_peer_disconnect() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let runtime = Arc::clone(fixture.cassie.runtime());
        let operation = uuid::Uuid::new_v4();
        let (closed, transport_closed) = oneshot::channel();
        observe_connection_close(closed);
        let (pause, observed, release) = worker_pause();
        arm(Probe {
            before: Some(Box::new(|cancellation| {
                pause(cancellation);
                NativePublicationControlScope::check_current().map_err(Into::into)
            })),
            ..Probe::default()
        });
        let client = fixture.start_registered_insert(operation).await;
        let cancellation = within(observed).await.unwrap();

        // Act
        drop(client);
        within(cancellation.wait_canceled()).await;
        within(transport_closed).await.unwrap();
        fixture.shutdown.request();
        within(async {
            while TcpStream::connect(fixture.address).await.is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let retained = !fixture.server.is_finished();
        let active = crate::rest::query_operations::is_active_for_test(operation);
        let occupied = runtime.try_begin_rest_worker().is_none();
        release.send(()).unwrap();
        fixture.stop().await;

        // Assert
        assert!(active);
        assert!(occupied);
        assert!(
            retained,
            "the REST listener returned while the disconnected worker was held"
        );
        assert!(!crate::rest::query_operations::is_active_for_test(
            operation
        ));
        assert!(runtime.try_begin_rest_worker().is_some());
    });
}

#[test]
fn should_return_408_when_the_rest_worker_observes_its_deadline_first() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (allow_timer, timer) = oneshot::channel();
        let mut limits = fixture.cassie.runtime().limits();
        limits.query_timeout_ms = 1;
        let observed_at = Instant::now();
        arm(Probe {
            deadline: Some(past_instant(observed_at, Duration::from_secs(2))),
            timer: Some(timer),
            before: Some(Box::new(move |_| {
                // The native check encounters both expired clocks. The outer
                // REST deadline was reached before the nested query deadline.
                let query = QueryExecutionControls::from_limits(
                    &limits,
                    past_instant(observed_at, Duration::from_secs(1)),
                );
                let _query = PublicationControlScope::enter(Some(&query));
                NativePublicationControlScope::check_current().map_err(Into::into)
            })),
            ..Probe::default()
        });

        // Act
        let status = within(fixture.start_insert().await).await.unwrap();
        drop(allow_timer);
        let rows = fixture.rows();
        fixture.stop().await;

        // Assert
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
        assert_eq!(rows, 0);
    });
}

async fn direct_query_deadline_response(
    rest_age: Duration,
    query_age: Duration,
) -> (StatusCode, usize) {
    let fixture = BoundRest::start().await;
    let (allow_timer, timer) = oneshot::channel();
    let mut limits = fixture.cassie.runtime().limits();
    limits.query_timeout_ms = 1;
    let observed_at = Instant::now();
    arm(Probe {
        deadline: Some(past_instant(observed_at, rest_age)),
        timer: Some(timer),
        before: Some(Box::new(move |cancellation| {
            QueryExecutionControls::with_cancellation(
                &limits,
                past_instant(observed_at, query_age),
                cancellation.clone(),
            )
            .check_interruption()
        })),
        ..Probe::default()
    });
    let status = within(fixture.start_insert().await).await.unwrap();
    drop(allow_timer);
    let rows = fixture.rows();
    fixture.stop().await;
    (status, rows)
}

#[test]
fn should_report_the_earlier_rest_deadline_from_query_controls() {
    // Arrange
    let driver = runtime();
    let rest_age = Duration::from_secs(2);
    let query_age = Duration::from_secs(1);

    // Act
    let result = driver.block_on(direct_query_deadline_response(rest_age, query_age));

    // Assert
    assert_eq!(result, (StatusCode::REQUEST_TIMEOUT, 0));
}

#[test]
fn should_report_the_earlier_query_deadline_from_query_controls() {
    // Arrange
    let driver = runtime();
    let rest_age = Duration::from_secs(1);
    let query_age = Duration::from_secs(2);

    // Act
    let result = driver.block_on(direct_query_deadline_response(rest_age, query_age));

    // Assert
    assert_eq!(result, (StatusCode::GATEWAY_TIMEOUT, 0));
}

#[test]
fn should_report_the_earlier_query_deadline_after_the_rest_timer_fires() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (allow_timer, timer) = oneshot::channel();
        let (pause, observed, release) = worker_pause();
        let mut limits = fixture.cassie.runtime().limits();
        limits.query_timeout_ms = 1;
        let observed_at = Instant::now();
        arm(Probe {
            deadline: Some(past_instant(observed_at, Duration::from_secs(1))),
            timer: Some(timer),
            before: Some(Box::new(move |cancellation| {
                let controls = QueryExecutionControls::with_cancellation(
                    &limits,
                    past_instant(observed_at, Duration::from_secs(2)),
                    cancellation.clone(),
                );
                pause(cancellation);
                controls.check_interruption()
            })),
            ..Probe::default()
        });
        let request = fixture.start_insert().await;
        let cancellation = within(observed).await.unwrap();

        // Act
        allow_timer.send(()).unwrap();
        within(cancellation.wait_canceled()).await;
        release.send(()).unwrap();
        let status = within(request).await.unwrap();
        let rows = fixture.rows();
        fixture.stop().await;

        // Assert
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(rows, 0);
    });
}

#[test]
fn should_return_408_when_the_rest_timer_cancels_admitted_work_first() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (allow_timer, timer) = oneshot::channel();
        let (pause, observed, release) = worker_pause();
        arm(Probe {
            timer: Some(timer),
            before: Some(Box::new(|cancellation| {
                pause(cancellation);
                NativePublicationControlScope::check_current().map_err(Into::into)
            })),
            ..Probe::default()
        });
        let request = fixture.start_insert().await;
        let cancellation = within(observed).await.unwrap();

        // Act
        allow_timer.send(()).unwrap();
        within(cancellation.wait_canceled()).await;
        release.send(()).unwrap();
        let status = within(request).await.unwrap();
        let rows = fixture.rows();
        fixture.stop().await;

        // Assert
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
        assert_eq!(rows, 0);
    });
}

#[test]
fn should_preserve_504_when_the_http_timer_observes_an_independent_query_deadline() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (allow_timer, timer) = oneshot::channel();
        let (pause, observed, release) = worker_pause();
        let mut limits = fixture.cassie.runtime().limits();
        limits.query_timeout_ms = 1;
        arm(Probe {
            timer: Some(timer),
            before: Some(Box::new(move |cancellation| {
                let controls = QueryExecutionControls::from_limits(
                    &limits,
                    past_instant(Instant::now(), Duration::from_secs(1)),
                );
                let outcome = controls.check_interruption();
                pause(cancellation);
                outcome
            })),
            ..Probe::default()
        });
        let request = fixture.start_insert().await;
        let cancellation = within(observed).await.unwrap();

        // Act
        allow_timer.send(()).unwrap();
        within(cancellation.wait_canceled()).await;
        release.send(()).unwrap();
        let status = within(request).await.unwrap();
        let rows = fixture.rows();
        fixture.stop().await;

        // Assert
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(rows, 0);
    });
}

#[test]
fn should_keep_a_confirmed_rest_write_successful_after_the_http_timer() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (allow_timer, timer) = oneshot::channel();
        let (pause, observed, release) = worker_pause();
        arm(Probe {
            timer: Some(timer),
            after: Some(Box::new(pause)),
            ..Probe::default()
        });
        let request = fixture.start_insert().await;
        let cancellation = within(observed).await.unwrap();
        let confirmed = fixture.rows();

        // Act
        allow_timer.send(()).unwrap();
        within(cancellation.wait_canceled()).await;
        release.send(()).unwrap();
        let status = within(request).await.unwrap();
        fixture.stop().await;

        // Assert
        assert_eq!(confirmed, 1);
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn should_preserve_an_explicit_rest_cancellation_when_the_http_timer_fires() {
    // Arrange
    runtime().block_on(async {
        let fixture = BoundRest::start().await;
        let (allow_timer, timer) = oneshot::channel();
        let (pause, observed, release) = worker_pause();
        arm(Probe {
            timer: Some(timer),
            before: Some(Box::new(|cancellation| {
                pause(cancellation);
                NativePublicationControlScope::check_current().map_err(Into::into)
            })),
            ..Probe::default()
        });
        let request = fixture.start_insert().await;
        let cancellation = within(observed).await.unwrap();

        // Act
        cancellation.cancel();
        allow_timer.send(()).unwrap();
        within(async {
            while fixture
                .cassie
                .runtime()
                .snapshot()
                .rest
                .admission_events_total
                .get("worker_timeout")
                .copied()
                .unwrap_or(0)
                == 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await;
        release.send(()).unwrap();
        let status = within(request).await.unwrap();
        let rows = fixture.rows();
        fixture.stop().await;

        // Assert
        assert_eq!(status.as_u16(), 499);
        assert_eq!(rows, 0);
    });
}

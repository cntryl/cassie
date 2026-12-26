use super::*;
use crate::transport::tls_identity::server_config_builder;
use uuid::Uuid;

#[test]
fn should_not_serve_ready_rest_overflow_after_its_admission_deadline() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let cassie =
                Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                    .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            client
                .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            let deadline = tokio::time::Instant::now();

            // Act
            serve_admission_rejection_until(
                socket,
                None,
                Duration::from_secs(10),
                Arc::new(Semaphore::new(1)),
                Arc::clone(cassie.runtime()),
                deadline,
            )
            .await;
            let mut response = Vec::new();
            let result = client.read_to_end(&mut response).await;

            // Assert
            assert!(
                result.is_ok() || result.unwrap_err().kind() == std::io::ErrorKind::ConnectionReset
            );
            assert_eq!(response, [] as [u8; 0]);
            assert_eq!(
                cassie
                    .runtime()
                    .snapshot()
                    .rest
                    .admission_events_total
                    .get("overflow_timeout"),
                Some(&1)
            );
        });
}

#[test]
fn should_expire_rest_overflow_before_a_late_tls_permit_is_used() {
    // Arrange
    use std::future::Future as _;
    use std::task::Poll;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::pause();
            let cassie =
                Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                    .unwrap();
            let identity =
                rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
            let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
                rustls::pki_types::PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der()),
            );
            let tls = Arc::new(
                server_config_builder()
                    .with_no_client_auth()
                    .with_single_cert(vec![identity.cert.der().clone()], key)
                    .unwrap(),
            );
            let handshakes = Arc::new(Semaphore::new(1));
            let held = Arc::clone(&handshakes).acquire_owned().await.unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            client
                .write_all(b"GET /health HTTP/1.1\r\n\r\n")
                .await
                .unwrap();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let work = serve_admission_rejection_until(
                socket,
                Some(tls),
                Duration::from_secs(10),
                handshakes,
                Arc::clone(cassie.runtime()),
                deadline,
            );
            tokio::pin!(work);
            std::future::poll_fn(|cx| {
                assert!(work.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;

            // Act
            tokio::time::advance(Duration::from_secs(10)).await;
            drop(held);
            work.await;

            // Assert
            assert_eq!(
                cassie
                    .runtime()
                    .snapshot()
                    .rest
                    .admission_events_total
                    .get("overflow_timeout"),
                Some(&1)
            );
            let mut response = Vec::new();
            let read = client.read_to_end(&mut response).await;
            assert!(
                read.is_ok() || read.unwrap_err().kind() == std::io::ErrorKind::ConnectionReset
            );
            assert_eq!(response, [] as [u8; 0]);
        });
}

#[test]
fn should_retain_registered_operation_until_disconnected_worker_finishes() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = crate::config::CassieRuntimeConfig::default();
            config.limits.rest_max_blocking_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
            let id = Uuid::new_v4();
            let cancellation = QueryCancellationHandle::new();
            let registration = crate::rest::query_operations::register(
                id,
                "owner".to_string(),
                cancellation.clone(),
            )
            .unwrap();
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(1);
            let request_cassie = Arc::clone(&cassie);
            let request_cancellation = cancellation.clone();
            let request = tokio::spawn(async move {
                run_rest_blocking_route_with_cancellation(
                    request_cassie,
                    &Method::POST,
                    "/api/v1/admin/query/execute",
                    Instant::now(),
                    "registered_request_test",
                    (request_cancellation, false, Some(registration)),
                    move |_, _| {
                        entered_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                        Err(CassieError::QueryCanceled)
                    },
                )
                .await
            });
            entered_rx.await.unwrap();

            // Act
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
            let active = crate::rest::query_operations::is_active_for_test(id);
            let occupied = cassie.runtime().try_begin_rest_worker().is_none();
            let canceled = cancellation.is_canceled();
            resume_tx.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while crate::rest::query_operations::is_active_for_test(id) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();

            // Assert
            assert!(active && occupied && canceled);
            assert!(cassie.runtime().try_begin_rest_worker().is_some());
        });
}

#[test]
fn should_return_499_when_an_owner_cancels_a_committed_response_after_the_timer() {
    use std::future::{poll_fn, Future};
    use std::task::Poll;

    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = Arc::new(
        Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
            .expect("memory Cassie"),
    );
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, "CREATE TABLE late_cancel_rows (id INT)", vec![])
        .expect("table");
    let id = Uuid::new_v4();
    let cancellation = QueryCancellationHandle::new();
    let registration =
        crate::rest::query_operations::register(id, "owner".into(), cancellation.clone())
            .expect("register query");
    let (allow_timer, timer) = tokio::sync::oneshot::channel();
    let (entered, converter) = tokio::sync::oneshot::channel();
    let (resume, blocked) = std::sync::mpsc::sync_channel(1);
    let guard = Duration::from_secs(10);

    // Act
    let (status, acknowledged) = runtime.block_on(async {
        lifecycle_test_hooks::arm(lifecycle_test_hooks::Probe {
            timer: Some(timer),
            ..lifecycle_test_hooks::Probe::default()
        });
        let worker_cassie = Arc::clone(&cassie);
        let worker_cancellation = cancellation.clone();
        let request = tokio::spawn(async move {
            run_rest_blocking_route_with_cancellation(
                worker_cassie,
                &Method::POST,
                "/api/v1/admin/query/execute",
                Instant::now(),
                "rest_admin_query_execute",
                (worker_cancellation, false, Some(registration)),
                move |cassie, cancellation| {
                    cassie.execute_sql_with_cancellation_converted(
                        &session,
                        "INSERT INTO late_cancel_rows VALUES (42) RETURNING id",
                        vec![],
                        cancellation,
                        |_, controls| {
                            entered.send(()).expect("converter observed");
                            blocked.recv_timeout(guard).expect("release converter");
                            controls.check_interruption()?;
                            Ok(super::super::json_response(StatusCode::OK, &"completed"))
                        },
                    )
                },
            )
            .await
        });
        tokio::time::timeout(guard, converter)
            .await
            .expect("converter hang guard")
            .expect("response converter started");
        allow_timer.send(()).expect("HTTP timer observed");
        tokio::time::timeout(guard, cancellation.wait_canceled())
            .await
            .expect("timer cancellation recorded");
        let mut cancel = std::pin::pin!(crate::rest::query_operations::cancel(id, "owner", guard));
        poll_fn(|context| {
            assert!(cancel.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;
        resume.send(()).expect("converter still owned");
        let status = tokio::time::timeout(guard, request)
            .await
            .expect("response hang guard")
            .expect("response task")
            .err()
            .map(|(status, _)| status.as_u16());
        (status, cancel.await)
    });
    let peer = cassie.create_session("root", None);
    let row = cassie
        .execute_sql(&peer, "SELECT id FROM late_cancel_rows", vec![])
        .expect("committed row");

    // Assert
    assert_eq!(acknowledged, Ok(()));
    assert_eq!(status, Some(499));
    assert_eq!(row.rows(), &[vec![crate::types::Value::Int64(42)]]);
}

#[test]
fn should_cancel_unregistered_response_when_dropped_during_post_timer_join() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = Arc::new(
        Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
            .expect("memory Cassie"),
    );
    cassie.startup().expect("startup");
    let cancellation = QueryCancellationHandle::new();
    let (allow_timer, timer) = tokio::sync::oneshot::channel();
    let (entered, converter) = tokio::sync::oneshot::channel();
    let (outcome, observed) = tokio::sync::oneshot::channel();
    let (resume, blocked) = std::sync::mpsc::sync_channel(1);
    let guard = Duration::from_secs(10);

    // Act
    let status = runtime.block_on(async {
        lifecycle_test_hooks::arm(lifecycle_test_hooks::Probe {
            timer: Some(timer),
            ..lifecycle_test_hooks::Probe::default()
        });
        let execution = RestRequestExecution::with_cancellation(guard, cancellation.clone());
        let request = tokio::spawn(async move {
            execution
                .run_blocking(
                    cassie,
                    "rest_admin_query_execute",
                    move |cassie, cancellation| {
                        let session = cassie.create_session("root", None);
                        let result = cassie.execute_sql_with_cancellation_converted(
                            &session,
                            "SELECT 1",
                            vec![],
                            cancellation,
                            |_, controls| {
                                entered.send(()).expect("converter observed");
                                blocked.recv_timeout(guard).expect("release converter");
                                controls.check_interruption()
                            },
                        );
                        outcome
                            .send(
                                result
                                    .as_ref()
                                    .err()
                                    .map(|error| error.descriptor().http_status),
                            )
                            .expect("worker outcome observed");
                        result
                    },
                )
                .await
        });
        tokio::time::timeout(guard, converter)
            .await
            .expect("converter hang guard")
            .expect("response converter started");
        allow_timer.send(()).expect("HTTP timer observed");
        tokio::time::timeout(guard, cancellation.wait_canceled())
            .await
            .expect("timer cancellation recorded");
        request.abort();
        assert!(request.await.expect_err("request dropped").is_cancelled());
        resume.send(()).expect("worker still owned");
        tokio::time::timeout(guard, observed)
            .await
            .expect("worker hang guard")
            .expect("worker reported outcome")
    });

    // Assert
    assert_eq!(status, Some(499));
}

#[test]
fn should_reject_rest_login_at_capacity_before_debiting_credentials() {
    // Arrange
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let mut config = crate::config::CassieRuntimeConfig {
            password: "test password".to_string(),
            auth_user_attempts_per_minute: 1,
            auth_ip_attempts_per_minute: 1,
            ..crate::config::CassieRuntimeConfig::default()
        };
        config.limits.max_password_auth_workers = 1;
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
        cassie.startup().unwrap();
        let held = cassie.runtime().try_begin_password_auth().unwrap();
        let execution = RestRequestExecution::new(Duration::from_secs(30));
        let attempt = |cassie: Arc<Cassie>, _: &QueryCancellationHandle| {
            cassie.authenticate_network_principal("root", Some("wrong"), None, std::net::Ipv4Addr::LOCALHOST.into()).map(|_| ())
        };

        // Act
        let full = execution.run_blocking(Arc::clone(&cassie), "rest_auth_login", attempt).await;
        let starts = cassie.runtime().snapshot().rest.blocking_started_total.get("rest_auth_login").copied().unwrap_or(0);
        drop(held);
        let invalid = execution.run_blocking(Arc::clone(&cassie), "rest_auth_login", attempt).await;
        let throttled = execution.run_blocking(cassie, "rest_auth_login", attempt).await;

        // Assert
        assert!(matches!(full, Err(RestBlockingError::Engine(CassieError::Execution(message))) if message == "password authentication capacity exhausted"));
        assert_eq!(starts, 0);
        assert!(matches!(invalid, Err(RestBlockingError::Engine(CassieError::Unauthorized))));
        assert!(matches!(throttled, Err(RestBlockingError::Engine(CassieError::AuthenticationRateLimited))));
    });
}

#[test]
fn should_hold_worker_capacity_after_request_future_is_dropped() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = crate::config::CassieRuntimeConfig::default();
            config.limits.rest_max_blocking_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(1);
            let request_cassie = Arc::clone(&cassie);
            let request = tokio::spawn(async move {
                RestRequestExecution::new(Duration::from_secs(30))
                    .run_blocking(request_cassie, "worker_test", move |_, _| {
                        entered_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                        Ok(())
                    })
                    .await
            });
            entered_rx.await.unwrap();

            // Act
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
            let occupied = cassie.runtime().try_begin_rest_worker().is_none();
            resume_tx.send(()).unwrap();
            let permit = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(permit) = cassie.runtime().try_begin_rest_worker() {
                        break permit;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();

            // Assert
            assert!(occupied);
            assert_eq!(permit.num_permits(), 1);
        });
}

#[test]
fn should_release_operation_registration_when_worker_admission_fails() {
    // Arrange
    use crate::rest::query_operations::{self, CancelError};

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = crate::config::CassieRuntimeConfig::default();
            config.limits.rest_max_blocking_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
            let permit = cassie.runtime().try_begin_rest_worker().unwrap();
            let id = Uuid::new_v4();
            let cancellation = QueryCancellationHandle::new();
            let registration =
                query_operations::register(id, "owner".to_string(), cancellation.clone()).unwrap();

            // Act
            let result = run_rest_blocking_route_with_cancellation(
                Arc::clone(&cassie),
                &Method::POST,
                "/api/v1/admin/query/execute",
                Instant::now(),
                "rest_query",
                (cancellation.clone(), false, Some(registration)),
                |_, _| panic!("unadmitted work must not execute"),
            )
            .await;
            let active_after_rejection = query_operations::is_active_for_test(id);
            let cancel_result = query_operations::cancel(id, "owner", Duration::ZERO).await;
            drop(permit);
            let retry =
                query_operations::register(id, "owner".to_string(), QueryCancellationHandle::new());

            // Assert
            assert!(matches!(result, Err((StatusCode::SERVICE_UNAVAILABLE, _))));
            assert!(!active_after_rejection);
            assert!(cancellation.is_canceled());
            assert_eq!(cancel_result, Err(CancelError::NotFound));
            assert!(retry.is_ok());
        });
}

fn cassie(label: &str) -> Arc<Cassie> {
    Arc::new(
        Cassie::new_with_data_dir(format!(
            "/tmp/cassie-rest-request-execution-{label}-{}",
            Uuid::new_v4()
        ))
        .expect("cassie"),
    )
}

#[test]
fn should_return_408_only_after_worker_acknowledges_cancellation() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = cassie("acknowledged-timeout");
    let execution = RestRequestExecution::new(Duration::from_millis(1));

    // Act
    let error = runtime.block_on(execution.run_blocking(
        Arc::clone(&cassie),
        "rest_timeout_test",
        |_cassie, cancellation| {
            while !cancellation.is_canceled() {
                std::thread::yield_now();
            }
            Err::<(), _>(CassieError::QueryCanceled)
        },
    ));

    // Assert
    assert!(matches!(error, Err(RestBlockingError::TimedOut)));
    assert_eq!(
        cassie
            .runtime()
            .snapshot()
            .rest
            .admission_events_total
            .get("worker_timeout"),
        Some(&1)
    );
}

#[test]
fn should_return_success_when_commit_wins_timeout_race() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = cassie("commit-wins");
    let execution = RestRequestExecution::new(Duration::from_millis(1));

    // Act
    let result = runtime.block_on(execution.run_blocking(
        cassie,
        "rest_commit_test",
        |_cassie, _cancellation| {
            std::thread::sleep(Duration::from_millis(5));
            Ok("committed")
        },
    ));

    // Assert
    assert_eq!(result.expect("successful commit must win"), "committed");
}

#[test]
fn should_preserve_scoped_scan_cancellation_in_the_blocking_worker() {
    // Arrange
    let _guard = cassie_runtime::controls::scan_control::query_scan_control_test_guard();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = cassie("scoped-scan-worker");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE scoped_rest_rows (value INT)",
            vec![],
        )
        .expect("create rows");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO scoped_rest_rows VALUES (1),(2),(3)",
            vec![],
        )
        .expect("seed rows");
    let execution = RestRequestExecution::new(Duration::from_secs(30));
    let before = cassie.midge.query_scan_entries_for_diagnostics();
    cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries(Some(1));

    // Act
    let result = runtime.block_on(execution.run_blocking(
        Arc::clone(&cassie),
        "scoped_scan_worker_test",
        move |cassie, cancellation| {
            cassie.execute_sql_with_cancellation(
                &session,
                "SELECT * FROM scoped_rest_rows",
                vec![],
                cancellation,
            )
        },
    ));
    cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries(None);
    let reads = cassie.midge.query_scan_entries_for_diagnostics() - before;
    let metrics = cassie.metrics();

    // Assert
    assert!(matches!(
        result,
        Err(RestBlockingError::Engine(CassieError::QueryCanceled))
    ));
    assert_eq!(reads, 1);
    assert_eq!(metrics["runtime"]["running_queries"].as_u64(), Some(0));
    assert_eq!(
        metrics["query"]["current_accounted_memory_bytes"].as_u64(),
        Some(0)
    );
}

async fn cancellation_probe(
    cassie: Arc<Cassie>,
    execution: RestRequestExecution,
    started: tokio::sync::oneshot::Sender<()>,
    observed: std::sync::mpsc::Sender<bool>,
) {
    let _ = execution
        .run_blocking(
            cassie,
            "rest_disconnect_test",
            move |_cassie, cancellation| {
                started.send(()).expect("started receiver");
                let hang_guard = Instant::now() + Duration::from_secs(10);
                while !cancellation.is_canceled() && Instant::now() < hang_guard {
                    std::thread::yield_now();
                }
                observed
                    .send(cancellation.is_canceled())
                    .expect("observed receiver");
                Err::<(), _>(CassieError::QueryCanceled)
            },
        )
        .await;
}

#[test]
fn should_cancel_worker_when_request_future_is_dropped() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = cassie("future-dropped");
    let execution = RestRequestExecution::new(Duration::from_secs(30));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (observed_tx, observed_rx) = std::sync::mpsc::channel();

    // Act
    let observed = runtime.block_on(async {
        let request = tokio::spawn(cancellation_probe(
            cassie,
            execution,
            started_tx,
            observed_tx,
        ));
        started_rx.await.expect("worker started");
        request.abort();
        let _ = request.await;
        observed_rx.recv_timeout(Duration::from_secs(15))
    });

    // Assert
    assert_eq!(observed, Ok(true));
}

#[test]
fn should_cancel_worker_when_http_client_disconnects() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cassie = cassie("client-disconnect");
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (observed_tx, observed_rx) = std::sync::mpsc::channel();
    let slots = Arc::new(std::sync::Mutex::new(Some((started_tx, observed_tx))));

    // Act
    let observed = runtime.block_on(async {
        let (mut client, server) = tokio::io::duplex(4096);
        let service = service_fn(move |_request: Request<hyper::body::Incoming>| {
            let cassie = Arc::clone(&cassie);
            let (started, observed) = slots.lock().expect("slots").take().expect("one request");
            async move {
                cancellation_probe(
                    cassie,
                    RestRequestExecution::new(Duration::from_secs(30)),
                    started,
                    observed,
                )
                .await;
                Ok::<_, Infallible>(hyper::Response::new(String::new()))
            }
        });
        let connection =
            tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(server), service));
        tokio::io::AsyncWriteExt::write_all(
            &mut client,
            b"GET /query HTTP/1.1\r\nHost: cassie\r\n\r\n",
        )
        .await
        .expect("send request");
        started_rx.await.expect("worker started");
        drop(client);
        let _ = connection.await;
        observed_rx.recv_timeout(Duration::from_secs(15))
    });

    // Assert
    assert_eq!(observed, Ok(true));
}

type TlsClient = tokio_rustls::client::TlsStream<tokio::io::DuplexStream>;

/// A served TLS connection over a pipe that holds `capacity` bytes, after its
/// client sent one request.
async fn requesting_tls_client(capacity: usize) -> (TlsClient, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncWriteExt;
    let cassie =
        Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default()).unwrap();
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        identity.signing_key.serialize_der(),
    ));
    let mut tls = server_config_builder()
        .with_no_client_auth()
        .with_single_cert(vec![identity.cert.der().clone()], key)
        .unwrap();
    // A small pipe cannot take the tickets before the client reads.
    tls.send_tls13_tickets = 0;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(identity.cert.der().clone()).unwrap();
    let trust = rustls::ClientConfig::builder_with_provider(Arc::clone(tls.crypto_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let (server, client) = tokio::io::duplex(capacity);
    let (server, client) = tokio::join!(
        TlsAcceptor::from(Arc::new(tls)).accept(server),
        tokio_rustls::TlsConnector::from(Arc::new(trust))
            .connect("localhost".try_into().unwrap(), client),
    );
    let mut client = client.unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let context = AcceptedConnection {
        cassie: Arc::new(cassie),
        admin_ui: Arc::new(AdminUiStaticFiles::new(PathBuf::new())),
        shutdown: Arc::new(Shutdown::new()),
        peer: address,
        listener: address,
        oidc: None,
    };
    let serving = tokio::spawn(serve_application(server.unwrap(), context, true));
    client
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    client.flush().await.unwrap();
    (client, serving)
}

fn with_paused_clock(scenario: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(300), scenario)
                .await
                .expect("the scenario ends");
        });
}

/// Refs #1761. A client that gets no `close_notify` reports a broken
/// connection when it uses its idle connection again.
#[test]
fn should_close_an_idle_tls_connection_without_truncating_it() {
    with_paused_clock(async {
        // Arrange
        use tokio::io::AsyncReadExt;
        let (mut client, serving) = requesting_tls_client(64 * 1024).await;
        let mut answer = Vec::new();
        let started = tokio::time::Instant::now();

        // Act
        let end = client.read_to_end(&mut answer).await;

        // Assert
        assert!(answer.starts_with(b"HTTP/1.1 200"));
        assert!(end.is_ok(), "{end:?}");
        assert!(started.elapsed() >= REST_HEADER_READ_TIMEOUT);
        serving.await.unwrap();
    });
}

/// Refs #1761. The pipe is too small for the `close_notify` of the server.
#[test]
fn should_release_an_idle_tls_connection_whose_client_stopped_reading() {
    with_paused_clock(async {
        // Arrange
        use tokio::io::AsyncReadExt;
        let (mut client, serving) = requesting_tls_client(8).await;
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\n") {
            answer.push(client.read_u8().await.unwrap());
        }
        let head = String::from_utf8(answer).unwrap().to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .expect("the answer names its length");
        let mut body = vec![0; length.parse().unwrap()];
        client.read_exact(&mut body).await.unwrap();

        // Act
        let released = tokio::time::timeout(Duration::from_secs(60), serving).await;

        // Assert
        assert!(head.starts_with("http/1.1 200"));
        released.expect("the connection task ends").unwrap();
    });
}

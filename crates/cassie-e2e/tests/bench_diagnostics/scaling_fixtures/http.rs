use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_test_support::support_sql::with_test_root_password;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;
use serde_json::json;

use super::workloads::{http_transport_for_listener, http_transport_query, BenchContext};

struct TraceWriter(Arc<Mutex<Vec<u8>>>);

impl Write for TraceWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("HTTP trace buffer").write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn trace_field<'a>(line: &'a str, name: &str) -> &'a str {
    line.split_ascii_whitespace()
        .filter_map(|word| word.split_once('='))
        .find_map(|(field, value)| (field == name).then_some(value))
        .unwrap_or_else(|| panic!("HTTP trace field {name} missing from {line}"))
}

fn assert_correlated_http_trace(trace: &str) {
    let requests: Vec<_> = trace
        .lines()
        .filter(|line| line.contains("REST received benchmark HTTP request"))
        .collect();
    assert_eq!(requests.len(), 4, "{trace}");
    for request in requests {
        let attempt = trace_field(request, "attempt");
        let peer = trace_field(request, "peer");
        let listener = trace_field(request, "listener");
        for event in [
            "benchmark HTTP request started",
            "benchmark HTTP response received",
        ] {
            assert!(
                trace
                    .lines()
                    .filter(|line| line.contains(event))
                    .any(|line| {
                        trace_field(line, "attempt") == attempt
                            && trace_field(line, "listener") == listener
                    }),
                "{event} missing for attempt {attempt}: {trace}"
            );
        }
        assert!(
            trace
                .lines()
                .filter(|line| line.contains("REST HTTP connection closed"))
                .any(|line| trace_field(line, "peer") == peer
                    && trace_field(line, "listener") == listener),
            "closure missing for {peer} on {listener}: {trace}"
        );
    }
}

fn admitted_connections(cassie: &Cassie) -> u64 {
    cassie
        .runtime()
        .snapshot()
        .rest
        .admission_events_total
        .get("connection_admitted")
        .copied()
        .unwrap_or_default()
}

#[test]
fn should_reopen_the_https_pool_at_each_transport_phase_boundary() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-https-phase-tls");
    std::fs::create_dir(directory.path()).expect("create the HTTPS identity directory");
    let certificate = directory.path().join("cert.pem");
    let key = directory.path().join("key.pem");
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .expect("generate the benchmark-style self-signed TLS identity");
    std::fs::write(&certificate, identity.cert.pem()).expect("write test certificate");
    std::fs::write(&key, identity.signing_key.serialize_pem()).expect("write test key");
    let config = with_test_root_password(CassieRuntimeConfig {
        rest_tls_cert_file: Some(certificate.to_string_lossy().into_owned()),
        rest_tls_key_file: Some(key.to_string_lossy().into_owned()),
        ..CassieRuntimeConfig::default()
    });
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("create memory fixture");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("start benchmark fixture");
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (id TEXT, title TEXT)",
            vec![],
        )
        .expect("create the measured query's relation");
    for index in 1..=20 {
        let id = format!("doc-{index}");
        context
            .cassie
            .midge
            .put_document(
                "bench_documents",
                Some(id.clone()),
                json!({"id": id, "title": format!("title-{index}")}),
            )
            .expect("seed a measured query row");
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&trace);
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "cassie::http_diagnostics=trace",
        ))
        .with_writer(move || TraceWriter(Arc::clone(&sink)))
        .finish();
    // Keep tracing-core's multi-dispatcher path active while capturing. A
    // sibling without a local subscriber can be first to register a shared
    // HTTP callsite. Keep the maximum level OFF while the anchor is the only
    // registered dispatcher, so first registrations wait for the capture.
    let _registration_anchor = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing_subscriber::filter::LevelFilter::OFF)
            .finish(),
    );
    let _trace_guard = tracing::subscriber::set_default(subscriber);
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut http = http_transport_for_listener(&context, listener, &config)
                .await
                .expect("start and authenticate the real HTTPS fixture");
            let setup_connections = admitted_connections(&context.cassie);

            // Act
            let mut phases = Vec::new();
            for _ in 0..2 {
                http.begin_request_phase().expect("create the phase pool");
                let warmup = http_transport_query(&http).await;
                let after_warmup = admitted_connections(&context.cassie);
                let sample = http_transport_query(&http).await;
                let after_sample = admitted_connections(&context.cassie);
                phases.push((warmup, sample, after_warmup, after_sample));
            }
            http.shutdown().await.expect("join the HTTPS listener");

            // Assert
            assert_eq!(
                phases,
                [
                    (1, 1, setup_connections + 1, setup_connections + 1),
                    (1, 1, setup_connections + 2, setup_connections + 2),
                ],
            );
        })
        .await
        .expect("finish authenticated HTTPS queries and cleanup");
    });
    let trace = trace.lock().expect("read HTTP trace buffer");
    assert_correlated_http_trace(std::str::from_utf8(&trace).expect("HTTP trace UTF-8"));
}

fn tier4_test_context(config: &CassieRuntimeConfig) -> BenchContext {
    let cassie =
        Cassie::new_in_memory_with_config(config.clone()).expect("memory transport fixture");
    BenchContext::start(cassie, PathBuf::new()).expect("start benchmark fixture")
}

fn run_tier4_transport_test(test: impl std::future::Future<Output = ()>) {
    super::workloads::runtime().block_on(async {
        tokio::time::timeout(Duration::from_secs(10), test)
            .await
            .expect("finish Tier 4 fixture startup and shutdown");
    });
}

#[test]
fn should_authenticate_tier4_transports_with_a_resolved_empty_bootstrap_password() {
    use super::workloads::{
        pgwire_transport_binary_query, pgwire_transport_for_context_with_config,
        pgwire_transport_simple_query, resolve_tier4_fixture_config, TIER4_TRANSPORT_QUERY,
    };

    // Arrange
    let mut incoming = CassieRuntimeConfig::default();
    incoming.password.clear();
    incoming.limits.query_timeout_ms = 8_000;
    let config = resolve_tier4_fixture_config(incoming);
    let context = tier4_test_context(&config);
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (id TEXT, title TEXT, score INT)",
            vec![],
        )
        .unwrap();
    let rows = (0..20)
        .map(|index| format!("('doc-{index}', 'title-1', 1)"))
        .collect::<Vec<_>>()
        .join(", ");
    context
        .cassie
        .execute_sql(
            &context.session,
            &format!("INSERT INTO bench_documents VALUES {rows}"),
            vec![],
        )
        .unwrap();

    run_tier4_transport_test(async {
        // Act
        let pgwire = pgwire_transport_for_context_with_config(&context, &config)
            .await
            .expect("authenticate normal and binary pgwire clients");
        let http = super::workloads::http_transport_context_with_config(&context, &config)
            .await
            .expect("authenticate HTTP transport");
        let pgwire_rows = pgwire_transport_simple_query(&pgwire, TIER4_TRANSPORT_QUERY).await;
        let binary_rows = pgwire_transport_binary_query(&pgwire).await;
        let http_requests = http_transport_query(&http).await;
        pgwire.shutdown().await.expect("join pgwire listener");
        http.shutdown().await.expect("join HTTP listener");

        // Assert
        assert_ne!(config.password.as_str(), "");
        assert_eq!(context.cassie.runtime().limits().query_timeout_ms, 8_000);
        assert_eq!((pgwire_rows, binary_rows, http_requests), (20, 20, 1));
    });
}

#[test]
fn should_preserve_an_explicit_tier4_bootstrap_password() {
    use std::cmp::Ordering::Equal;

    use super::workloads::resolve_tier4_fixture_config;

    // Arrange
    let original = CassieRuntimeConfig {
        password: "explicit-tier4-fixture-secret".to_owned(),
        rest_tls_cert_pem: Some("supplied-certificate".to_owned()),
        rest_tls_key_pem: Some("supplied-key".to_owned()),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let resolved = resolve_tier4_fixture_config(original.clone());

    // Assert
    assert_eq!(
        resolved.password.cmp(&original.password),
        Equal,
        "password changed"
    );
    assert_eq!(
        resolved.rest_tls_cert_pem.cmp(&original.rest_tls_cert_pem),
        Equal,
        "TLS certificate changed"
    );
    assert_eq!(
        resolved.rest_tls_key_pem.cmp(&original.rest_tls_key_pem),
        Equal,
        "TLS key changed"
    );
}

#[test]
fn should_return_the_typed_http_startup_error_from_the_owned_listener() {
    use cassie_runtime::CassieError;
    use tokio::net::TcpListener;

    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.password.clear();
    let context = tier4_test_context(&config);
    run_tier4_transport_test(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        // Act
        let error = http_transport_for_listener(&context, listener, &config)
            .await
            .err()
            .expect("passwordless startup fails");
        let rebound = TcpListener::bind(address).await;

        // Assert
        assert!(matches!(
            error,
            CassieError::Configuration(message)
                if message == format!("bootstrap password is empty for network listener '{address}'")
        ));
        assert!(rebound.is_ok(), "failed startup releases its listener");
    });
}

#[test]
fn should_release_the_http_listener_given_a_client_authentication_failure() {
    use cassie_runtime::CassieError;
    use tokio::net::TcpListener;

    // Arrange
    let server = with_test_root_password(CassieRuntimeConfig::default());
    let context = tier4_test_context(&server);
    let mut client = server;
    client.password.push_str("-wrong");
    run_tier4_transport_test(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        // Act
        let error = http_transport_for_listener(&context, listener, &client)
            .await
            .err()
            .expect("real HTTP login uses the resolved client credential");
        let rebound = TcpListener::bind(address).await;

        // Assert
        assert!(matches!(
            error,
            CassieError::Execution(message) if message.contains("401")
        ));
        assert!(
            rebound.is_ok(),
            "authentication failure releases its listener"
        );
    });
}

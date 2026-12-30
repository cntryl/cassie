use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_postgres::{Client, NoTls};

#[path = "support/performance_benchmarks.rs"]
pub mod performance_benchmarks;
#[path = "support/stress.rs"]
pub mod stress;
#[path = "support/workloads.rs"]
mod workloads;

#[cfg(any(
    target_os = "linux",
    all(unix, feature = "replay-benchmark-observation")
))]
#[path = "tier5_connection_storm/login.rs"]
mod login;
#[cfg(target_os = "linux")]
#[path = "tier5_connection_storm/login_hosted.rs"]
mod login_hosted;
#[cfg(target_os = "linux")]
#[path = "tier5_connection_storm/login_quota.rs"]
mod login_quota;

const OWNER: &str = "tier5_connection_storm";
const ROWS: usize = 10_000;
const SESSIONS: usize = 4;
const HANDSHAKES: usize = 32;
const OVERFLOW: usize = 16;
const HELD_OVERFLOW: usize = 8;
const BURST: usize = 24;
const DEADLINE: Duration = Duration::from_secs(30);
const CANCEL_DEADLINE: Duration = Duration::from_secs(5);
const QUERY: &str = "SELECT id, title FROM bench_documents WHERE title = $1 LIMIT 20";

struct Connected {
    client: Client,
    connection: tokio::task::JoinHandle<()>,
}

async fn connect(config: &tokio_postgres::Config) -> Result<Connected, tokio_postgres::Error> {
    let (client, connection) = config.connect(NoTls).await?;
    let connection = tokio::spawn(async move {
        if let Err(error) = connection.await {
            eprintln!("connection-storm client connection ended: {error}");
        }
    });
    Ok(Connected { client, connection })
}

async fn close(connected: Connected) {
    drop(connected.client);
    tokio::time::timeout(DEADLINE, connected.connection)
        .await
        .expect("client connection closes")
        .expect("client task completes");
}

struct Storm {
    address: SocketAddr,
    client_config: tokio_postgres::Config,
    sessions: Vec<Connected>,
    cassie: Arc<cassie::app::Cassie>,
}

#[derive(Clone, Copy)]
enum BurstResult {
    Rejected,
    Closed,
}

async fn burst_connection(address: SocketAddr) -> BurstResult {
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect burst socket");
    let mut payload = vec![0, 3, 0, 0];
    payload.extend_from_slice(b"user\0root\0database\0postgres\0\0");
    let length = u32::try_from(payload.len() + 4).expect("startup length");
    let mut frame = length.to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    if let Err(error) = stream.write_all(&frame).await {
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
            ),
            "unexpected burst write error: {error}"
        );
        return BurstResult::Closed;
    }
    let mut tag = [0_u8; 1];
    match stream.read_exact(&mut tag).await {
        Ok(_) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
            ) =>
        {
            return BurstResult::Closed
        }
        Err(error) => panic!("unexpected burst read error: {error}"),
    }
    assert_eq!(tag, [b'E'], "overload response must be an error frame");
    let length = stream.read_u32().await.expect("error frame length");
    assert!((4..=8192).contains(&length), "invalid error frame length");
    let mut body = vec![0; usize::try_from(length - 4).expect("error body length")];
    stream
        .read_exact(&mut body)
        .await
        .expect("complete error frame");
    assert!(
        body.windows(7).any(|field| field == b"C53300\0"),
        "unexpected error frame: {body:?}"
    );
    BurstResult::Rejected
}

impl Storm {
    async fn sample(&mut self) -> usize {
        let started = Instant::now();
        // An SSL negotiation response is an observable admission boundary: the
        // overflow task remains occupied waiting for each subsequent startup frame.
        let mut held = Vec::new();
        for _ in 0..HELD_OVERFLOW {
            let mut stream = tokio::net::TcpStream::connect(self.address)
                .await
                .expect("connect held overflow socket");
            stream
                .write_all(&[0, 0, 0, 8, 4, 210, 22, 47])
                .await
                .expect("write SSL request");
            assert_eq!(
                tokio::time::timeout(DEADLINE, stream.read_u8())
                    .await
                    .expect("overflow negotiation deadline")
                    .expect("overflow negotiation"),
                b'N'
            );
            held.push(stream);
        }
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..BURST {
            let address = self.address;
            tasks.spawn(async move {
                tokio::time::timeout(DEADLINE, burst_connection(address))
                    .await
                    .expect("burst connection deadline")
            });
        }
        // The listener and clients share this process. Sample its RSS and cumulative CPU
        // time without blocking the runtime that is processing the burst.
        let process_sample = tokio::task::spawn_blocking(process_resources);
        let query_started = Instant::now();
        let rows = self.sessions[0]
            .client
            .query(QUERY, &[&"title-1"])
            .await
            .expect("established query during burst");
        assert_eq!(rows.len(), 20);
        let query_elapsed = query_started.elapsed();
        let during = self.cassie.metrics();
        assert!(
            during["pgwire"]["active_overflow_connections"]
                .as_u64()
                .is_some_and(|count| count >= u64::try_from(HELD_OVERFLOW).expect("held count")),
            "held overflow work must remain active during the established query"
        );
        let resources = process_sample.await.expect("process sample task");
        let mut rejected = 0;
        let mut closed = 0;
        while let Some(result) = tasks.join_next().await {
            match result.expect("burst task") {
                BurstResult::Rejected => rejected += 1,
                BurstResult::Closed => closed += 1,
            }
        }
        assert_eq!(rejected + closed, BURST);
        assert!(
            rejected > 0,
            "burst should observe at least one explicit rejection"
        );
        drop(held);

        self.cancel_held_query().await;

        close(self.sessions.pop().expect("occupied session")).await;
        let recovery_started = Instant::now();
        let (recovered, recovery_attempts) = tokio::time::timeout(DEADLINE, async {
            let mut attempts = 0_u64;
            loop {
                attempts += 1;
                match connect(&self.client_config).await {
                    Ok(client) => break (client, attempts),
                    Err(error) if error.code().is_some_and(|code| code.code() == "53300") => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(error) => panic!("unexpected recovery error: {error}"),
                }
            }
        })
        .await
        .expect("recovery deadline");
        let recovery_elapsed = recovery_started.elapsed();
        assert_eq!(
            recovered
                .client
                .query("SELECT 1", &[])
                .await
                .expect("recovery query")
                .len(),
            1
        );
        self.sessions.push(recovered);
        let after = self.cassie.metrics();
        eprintln!(
            "connection_storm held_overflow={HELD_OVERFLOW} burst={BURST} explicit_rejections={rejected} immediate_closes={closed} established_query_ns={} recovery_ns={} recovery_attempts={recovery_attempts} sample_ns={} process_rss_kib_and_cpu_time={} during={} after={}",
            query_elapsed.as_nanos(), recovery_elapsed.as_nanos(), started.elapsed().as_nanos(), resources, during, after
        );
        BURST
    }
    async fn cancel_held_query(&self) {
        let client = &self.sessions[0].client;
        let cancel_token = client.cancel_token();
        let (_pause, entered, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        let cancel = async {
            tokio::task::spawn_blocking(move || entered.recv_timeout(CANCEL_DEADLINE))
                .await
                .expect("sleep-entry observer task")
                .expect("query reached the sleep boundary");
            let mut cancel_socket = tokio::net::TcpStream::connect(self.address)
                .await
                .expect("connect cancellation lane");
            cancel_token
                .cancel_query_raw(&mut cancel_socket, NoTls)
                .await
                .expect("send cancellation");
            let mut byte = [0_u8; 1];
            assert_eq!(
                cancel_socket
                    .read(&mut byte)
                    .await
                    .expect("cancellation EOF"),
                0,
                "cancel response is silent"
            );
            resume.send(()).expect("resume the canceled query");
        };
        // Poll both peers on the benchmark's current-thread runtime so the
        // server can capture the thread-local pause for this query.
        let (result, ()) = tokio::time::timeout(CANCEL_DEADLINE, async {
            tokio::join!(client.simple_query("SELECT pg_sleep(30)"), cancel)
        })
        .await
        .expect("the active query is canceled promptly");
        let error = result.expect_err("the active query returns a cancellation error");
        assert_eq!(
            error.code().map(tokio_postgres::error::SqlState::code),
            Some("57014")
        );
    }
}

fn process_resources() -> String {
    let process_id = std::process::id().to_string();
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-o", "time=", "-p", &process_id])
        .output();
    output
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unavailable".to_owned(),
            |output| {
                String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .replace(' ', ",")
            },
        )
}

fn configure_plaintext_fixture() {
    // This standalone benchmark controls both the embedded runtime and listener.
    // Clear workload trust before either one parses the process environment.
    for key in [
        "CASSIE_PGWIRE_TLS_CERT_FILE",
        "CASSIE_PGWIRE_TLS_KEY_FILE",
        "CASSIE_PGWIRE_TLS_CERT_PEM",
        "CASSIE_PGWIRE_TLS_KEY_PEM",
        "CASSIE_PGWIRE_AWS_IAM_TRUST_FILE",
        "CASSIE_PGWIRE_WORKLOAD_TRUST_FILE",
        "CASSIE_PGWIRE_AWS_IAM_ACCOUNT_ID",
        "CASSIE_PGWIRE_AWS_IAM_ISSUER",
        "CASSIE_PGWIRE_AWS_IAM_AUDIENCE",
        "CASSIE_PGWIRE_AWS_IAM_ALGORITHMS",
        "CASSIE_PGWIRE_AWS_IAM_MAX_TOKEN_LIFETIME_SECONDS",
        "CASSIE_PGWIRE_AZURE_TENANT_ID",
        "CASSIE_PGWIRE_AZURE_AUDIENCE",
        "CASSIE_PGWIRE_AZURE_TOKEN_VERSION",
        "CASSIE_PGWIRE_GOOGLE_AUDIENCE",
    ] {
        std::env::remove_var(key);
    }
}

fn client_config(
    address: SocketAddr,
    server_config: &CassieRuntimeConfig,
) -> tokio_postgres::Config {
    let mut client_config = tokio_postgres::Config::new();
    client_config
        .host("127.0.0.1")
        .port(address.port())
        .user("root")
        .dbname(&server_config.database)
        .password(&server_config.password)
        .ssl_mode(tokio_postgres::config::SslMode::Disable);
    client_config
}

fn main() {
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == login_hosted::CHILD_ARGUMENT)
    {
        return login_hosted::run_child();
    }
    if std::env::var_os("BENCH_PASSWORD_LOGIN_PROFILE").is_some() {
        assert_eq!(
            std::env::var("BENCH_PASSWORD_LOGIN_PROFILE").as_deref(),
            Ok("1")
        );
        #[cfg(all(unix, feature = "replay-benchmark-observation"))]
        return login::run();
        #[cfg(not(all(unix, feature = "replay-benchmark-observation")))]
        panic!("password login profiling requires Unix and replay-benchmark-observation");
    }

    run_connection_storm();
    #[cfg(target_os = "linux")]
    if login_hosted::selected() {
        login_hosted::run();
    }
}

fn run_connection_storm() {
    let mut runner = stress::runner(performance_benchmarks::BenchmarkTier::Tier5, OWNER);
    let case = stress::StressCase::new("connection_storm", "10k").runtime_contract(
        stress::FixtureDeclaration::new(performance_benchmarks::FixtureClass::Scaling, ROWS, OWNER),
        stress::OperationUnit::Workflow,
    );
    if !runner.is_enabled(&case) {
        runner.finish();
        return;
    }
    if std::env::var_os("CASSIE_ROOT_PASSWORD").is_none() {
        std::env::set_var("CASSIE_ROOT_PASSWORD", uuid::Uuid::new_v4().to_string());
    }
    std::env::set_var("CASSIE_STORAGE_MODE", "memory");
    configure_plaintext_fixture();
    let setup = Instant::now();
    let runtime = workloads::runtime();
    let fixture = runtime
        .block_on(workloads::scalar_context(
            OWNER,
            ROWS,
            workloads::ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
            ROWS,
        ))
        .expect("connection storm fixture");
    let mut server_config = CassieRuntimeConfig::from_env().expect("server config");
    server_config.limits.pgwire_max_connections = SESSIONS;
    server_config.limits.pgwire_max_pending_handshakes = HANDSHAKES;
    server_config.limits.pgwire_max_overflow_connections = OVERFLOW;
    server_config.pgwire_tls_cert_file = None;
    server_config.pgwire_tls_key_file = None;
    server_config.pgwire_tls_cert_pem = None;
    server_config.pgwire_tls_key_pem = None;
    server_config.pgwire_aws_iam_trust_file = None;
    server_config.pgwire_workload_trust_file = None;
    server_config.pgwire_workload_env = None;
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .expect("bind listener");
    let address = listener.local_addr().expect("listener address");
    let shutdown = Arc::new(Shutdown::new());
    let server = runtime.spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
        listener,
        fixture.cassie.clone(),
        server_config.clone(),
        shutdown.clone(),
    ));
    let client_config = client_config(address, &server_config);
    let mut storm = Storm {
        address,
        client_config,
        sessions: Vec::new(),
        cassie: fixture.cassie.clone(),
    };
    runtime.block_on(async {
        for _ in 0..SESSIONS {
            storm
                .sessions
                .push(connect(&storm.client_config).await.expect("occupy session"));
        }
    });
    let case = case
        .metadata("setup_time_ns", setup.elapsed().as_nanos().to_string())
        .metadata("execution_result_cache_hits", "0")
        .metadata("failed_operations", "0")
        .metadata("result_cardinality", BURST.to_string())
        .metadata("trust_class", "diagnostic")
        .metadata("measurement_shape", "connection_storm_and_recovery")
        .metadata("session_limit", SESSIONS.to_string())
        .metadata("handshake_limit", HANDSHAKES.to_string())
        .metadata("overflow_limit", OVERFLOW.to_string())
        .metadata("burst_connections", BURST.to_string())
        .runtime_evidence({
            let cassie = fixture.cassie.clone();
            move || cassie.metrics()
        });
    runner.measure_batch(case, 1, || runtime.block_on(storm.sample()));
    runtime.block_on(async {
        while let Some(session) = storm.sessions.pop() {
            close(session).await;
        }
        shutdown.request();
        tokio::time::timeout(DEADLINE, server)
            .await
            .expect("server shutdown deadline")
            .expect("server task")
            .expect("server shutdown");
        workloads::wait_for_pgwire_session_cleanup(&fixture).await;
    });
    assert_eq!(
        fixture.cassie.metrics()["pgwire"]["active_sessions"].as_u64(),
        Some(0)
    );
    fixture.cassie.shutdown();
    runner.finish();
}

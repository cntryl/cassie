//! Bound-listener tests for wire operation cancellation and transport lifetime.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::shutdown::Shutdown;
use cassie_runtime::CassieError;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) enum WorkerBoundary {
    Before,
    After,
}

type PauseKey = (usize, &'static str, WorkerBoundary);
type Admission = Option<Weak<Semaphore>>;

struct WorkerPause {
    entered: oneshot::Sender<Admission>,
    resume: mpsc::Receiver<()>,
}

struct Pause {
    key: PauseKey,
    entered: oneshot::Receiver<Admission>,
    resume: mpsc::SyncSender<()>,
}

fn pauses() -> &'static Mutex<HashMap<PauseKey, WorkerPause>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PauseKey, WorkerPause>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn pause_worker(
    runtime_key: usize,
    operation: &'static str,
    boundary: WorkerBoundary,
    admission: Admission,
) {
    let pause = pauses()
        .lock()
        .unwrap()
        .remove(&(runtime_key, operation, boundary));
    if let Some(pause) = pause {
        if pause.entered.send(admission).is_ok() {
            let _ = pause.resume.recv_timeout(Duration::from_secs(30));
        }
    }
}

impl Pause {
    fn install(cassie: &Cassie, operation: &'static str, boundary: WorkerBoundary) -> Self {
        let key = (
            super::blocking::cleanup_test_hooks::key(cassie),
            operation,
            boundary,
        );
        let (entered, entered_rx) = oneshot::channel();
        let (resume, resume_rx) = mpsc::sync_channel(1);
        let replaced = pauses().lock().unwrap().insert(
            key,
            WorkerPause {
                entered,
                resume: resume_rx,
            },
        );
        assert!(replaced.is_none());
        Self {
            key,
            entered: entered_rx,
            resume,
        }
    }

    async fn wait(&mut self) -> Admission {
        (&mut self.entered).await.expect("selected wire worker")
    }

    fn release(&self) {
        self.resume.send(()).expect("resume selected wire worker");
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        pauses().lock().unwrap().remove(&self.key);
    }
}

fn run_test(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(20), test)
                .await
                .expect("wire test exceeded its hang guard");
        });
}

struct WireHarness {
    cassie: Arc<Cassie>,
    session: CassieSession,
    address: SocketAddr,
    shutdown: Arc<Shutdown>,
    server: tokio::task::JoinHandle<Result<(), CassieError>>,
}

impl WireHarness {
    async fn bind(max_connections: usize) -> (Self, Client) {
        Self::bind_with_config(max_connections, CassieRuntimeConfig::default()).await
    }

    async fn bind_with_config(
        max_connections: usize,
        mut config: CassieRuntimeConfig,
    ) -> (Self, Client) {
        config.password = uuid::Uuid::new_v4().to_string();
        config.limits.pgwire_max_connections = max_connections;
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(&session, "CREATE TABLE wire_commit_rows (id INT)", vec![])
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(Shutdown::new());
        let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config.clone(),
            Arc::clone(&shutdown),
        ));
        let client = Client::connect(address, &config.password).await;
        (
            Self {
                cassie,
                session,
                address,
                shutdown,
                server,
            },
            client,
        )
    }

    async fn stop(self) {
        self.shutdown.request();
        self.server.await.unwrap().unwrap();
    }

    fn query(&self, sql: &str) -> Result<cassie_runtime::QueryResult, CassieError> {
        self.cassie.execute_sql(&self.session, sql, vec![])
    }
}

struct Client {
    socket: TcpStream,
    backend_key: Vec<u8>,
}

impl Client {
    async fn connect(address: SocketAddr, password: &str) -> Self {
        let mut client = Self {
            socket: TcpStream::connect(address).await.unwrap(),
            backend_key: Vec::new(),
        };
        let mut startup = 196_608_u32.to_be_bytes().to_vec();
        startup.extend_from_slice(b"user\0root\0database\0postgres\0\0");
        client
            .socket
            .write_u32(u32::try_from(startup.len() + 4).unwrap())
            .await
            .unwrap();
        client.socket.write_all(&startup).await.unwrap();
        assert_eq!(client.read_frame().await.0, b'R');
        let mut body = password.as_bytes().to_vec();
        body.push(0);
        client.send(b'p', &body).await;
        loop {
            let (tag, body) = client.read_frame().await;
            match tag {
                b'K' => client.backend_key = body,
                b'E' => panic!("startup rejected: {body:?}"),
                b'Z' => return client,
                _ => {}
            }
        }
    }

    fn process_id(&self) -> i32 {
        i32::from_be_bytes(self.backend_key[..4].try_into().unwrap())
    }

    async fn cancel(&self, address: SocketAddr) {
        let mut cancel = TcpStream::connect(address).await.unwrap();
        cancel
            .write_u32(u32::try_from(self.backend_key.len() + 8).unwrap())
            .await
            .unwrap();
        cancel.write_u32(80_877_102).await.unwrap();
        cancel.write_all(&self.backend_key).await.unwrap();
        assert_eq!(cancel.read(&mut [0]).await.unwrap(), 0);
    }

    async fn send(&mut self, tag: u8, body: &[u8]) {
        write_frame(&mut self.socket, tag, body).await.unwrap();
    }

    async fn simple(&mut self, sql: &[u8]) {
        self.send(b'Q', sql).await;
    }

    async fn extended(&mut self, sql: &[u8]) {
        let mut parse = vec![0];
        parse.extend_from_slice(sql);
        parse.extend_from_slice(&[0; 3]);
        self.send(b'P', &parse).await;
        self.send(b'B', &[0; 8]).await;
        self.send(b'E', &[0; 5]).await;
        self.send(b'S', &[]).await;
    }

    async fn read_frame(&mut self) -> (u8, Vec<u8>) {
        let tag = self.socket.read_u8().await.unwrap();
        let length = self.socket.read_u32().await.unwrap();
        let mut body = vec![0; usize::try_from(length - 4).unwrap()];
        self.socket.read_exact(&mut body).await.unwrap();
        (tag, body)
    }

    async fn through_ready(&mut self) -> Vec<(u8, Vec<u8>)> {
        let mut messages = Vec::new();
        loop {
            let message = self.read_frame().await;
            let ready = message.0 == b'Z';
            messages.push(message);
            if ready {
                return messages;
            }
        }
    }
}

async fn write_frame(socket: &mut TcpStream, tag: u8, body: &[u8]) -> io::Result<()> {
    socket.write_u8(tag).await?;
    socket
        .write_u32(u32::try_from(body.len() + 4).unwrap())
        .await?;
    socket.write_all(body).await
}

fn assert_idle(messages: &[(u8, Vec<u8>)]) {
    let (tag, ready) = messages.last().unwrap();
    assert_eq!(*tag, b'Z');
    assert_eq!(ready.as_slice(), b"I");
}

fn assert_cancellation(messages: &[(u8, Vec<u8>)]) {
    assert_idle(messages);
    assert!(
        messages.iter().any(|(tag, body)| {
            *tag == b'E'
                && body
                    .split(|byte| *byte == 0)
                    .any(|field| field == b"C57014")
        }),
        "expected SQLSTATE 57014: {messages:?}"
    );
}

fn assert_row(messages: &[(u8, Vec<u8>)], expected: u8) {
    assert_idle(messages);
    assert!(messages.iter().all(|(tag, _)| *tag != b'E'), "{messages:?}");
    let rows = messages
        .iter()
        .filter_map(|(tag, body)| (*tag == b'D').then_some(body.as_slice()))
        .collect::<Vec<_>>();
    assert_eq!(rows, [&[0, 1, 0, 0, 0, 1, expected][..]]);
}

async fn assert_connection_reusable(client: &mut Client) {
    client.simple(b"SELECT 9\0").await;
    assert_row(&client.through_ready().await, b'9');
}

async fn send_parameter_parse(client: &mut Client, sql: &[u8], parameter_oids: &[i32]) {
    let mut body = Vec::new();
    body.extend_from_slice(b"pgwire_dml_stmt\0");
    body.extend_from_slice(sql);
    body.push(0);
    body.extend_from_slice(
        &i16::try_from(parameter_oids.len())
            .expect("parameter OID count")
            .to_be_bytes(),
    );
    for oid in parameter_oids {
        body.extend_from_slice(&oid.to_be_bytes());
    }
    client.send(b'P', &body).await;
}

async fn send_statement_describe(client: &mut Client) {
    client.send(b'D', b"Spgwire_dml_stmt\0".as_slice()).await;
}

async fn send_bind(
    client: &mut Client,
    parameter_formats: &[i16],
    parameters: &[Option<Vec<u8>>],
    result_formats: &[i16],
) {
    let mut body = Vec::new();
    body.push(0);
    body.extend_from_slice(b"pgwire_dml_stmt\0");
    body.extend_from_slice(
        &i16::try_from(parameter_formats.len())
            .expect("parameter format count")
            .to_be_bytes(),
    );
    for format in parameter_formats {
        body.extend_from_slice(&format.to_be_bytes());
    }
    body.extend_from_slice(
        &i16::try_from(parameters.len())
            .expect("parameter count")
            .to_be_bytes(),
    );
    for parameter in parameters {
        match parameter {
            None => body.extend_from_slice(&(-1_i32).to_be_bytes()),
            Some(value) => {
                body.extend_from_slice(
                    &i32::try_from(value.len())
                        .expect("parameter value length")
                        .to_be_bytes(),
                );
                body.extend_from_slice(value);
            }
        }
    }
    body.extend_from_slice(
        &i16::try_from(result_formats.len())
            .expect("result format count")
            .to_be_bytes(),
    );
    for format in result_formats {
        body.extend_from_slice(&format.to_be_bytes());
    }
    client.send(b'B', &body).await;
}

#[test]
fn should_reject_prepared_dml_shadow_target_before_bind_complete() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        for sql in [
            "CREATE SCHEMA pgwire_authority_shadow",
            "CREATE TABLE public.pgwire_prepared_dml_authority_target (id INT PRIMARY KEY, n BIGINT)",
            "CREATE TABLE pgwire_authority_shadow.pgwire_prepared_dml_authority_target (id INT PRIMARY KEY, shadow_n BIGINT)",
            "INSERT INTO public.pgwire_prepared_dml_authority_target VALUES (1, 10)",
            "INSERT INTO pgwire_authority_shadow.pgwire_prepared_dml_authority_target VALUES (1, 20)",
        ] {
            harness
                .cassie
                .execute_sql(&harness.session, sql, Vec::new())
                .expect(sql);
        }

        send_parameter_parse(
            &mut client,
            b"UPDATE pgwire_prepared_dml_authority_target SET n = n + $1 WHERE id = 1",
            &[20],
        )
        .await;
        send_statement_describe(&mut client).await;
        client.send(b'S', &[]).await;
        let described = client.through_ready().await;

        // Act
        client
            .simple(b"SET search_path TO pgwire_authority_shadow, public\0")
            .await;
        let _ = client.through_ready().await;
        send_bind(
            &mut client,
            &[1],
            &[Some(3_i64.to_be_bytes().to_vec())],
            &[],
        )
        .await;
        client.send(b'S', &[]).await;
        let bound = client.through_ready().await;

        // Assert
        assert!(
            described.iter().all(|(tag, _)| *tag != b'E'),
            "Describe unexpectedly failed: {described:?}"
        );
        assert!(
            bound.iter().all(|(tag, _)| *tag != b'2'),
            "BindComplete must follow only authoritative planning: {bound:?}"
        );
        assert!(
            bound.iter().any(|(tag, body)| {
                *tag == b'E'
                    && body
                        .split(|byte| *byte == 0)
                        .any(|field| field == b"C42703")
            }),
            "expected SQLSTATE 42703 before BindComplete: {bound:?}"
        );
        assert_eq!(
            harness
                .query("SELECT n FROM public.pgwire_prepared_dml_authority_target",)
                .unwrap()
                .rows(),
            &[vec![crate::types::Value::Int64(10)]]
        );
        assert_eq!(
            harness
                .query(
                    "SELECT shadow_n FROM pgwire_authority_shadow.pgwire_prepared_dml_authority_target",
                )
                .unwrap()
                .rows(),
            &[vec![crate::types::Value::Int64(20)]]
        );
        harness.stop().await;
    });
}

#[test]
fn should_replan_prepared_dml_stale_descriptor_refresh_across_identical_target_replacement() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        for sql in [
            "CREATE TABLE pgwire_dml_stale_descriptor_target (id INT PRIMARY KEY, n BIGINT)",
            "INSERT INTO pgwire_dml_stale_descriptor_target VALUES (1, 10)",
        ] {
            harness
                .cassie
                .execute_sql(&harness.session, sql, Vec::new())
                .expect(sql);
        }
        send_parameter_parse(
            &mut client,
            b"UPDATE pgwire_dml_stale_descriptor_target SET n = n + $1 WHERE id = 1",
            &[20],
        )
        .await;
        send_statement_describe(&mut client).await;
        client.send(b'S', &[]).await;
        let described = client.through_ready().await;
        assert!(
            described.iter().all(|(tag, _)| *tag != b'E'),
            "Describe unexpectedly failed: {described:?}"
        );

        harness
            .cassie
            .execute_sql(
                &harness.session,
                "DROP TABLE pgwire_dml_stale_descriptor_target",
                Vec::new(),
            )
            .expect("drop stale target");
        harness
            .cassie
            .execute_sql(
                &harness.session,
                "CREATE TABLE pgwire_dml_stale_descriptor_target (id INT PRIMARY KEY, n BIGINT)",
                Vec::new(),
            )
            .expect("replace stale target");

        // Act
        send_bind(
            &mut client,
            &[1],
            &[Some(3_i64.to_be_bytes().to_vec())],
            &[],
        )
        .await;
        client.send(b'S', &[]).await;
        let bound = client.through_ready().await;

        // Assert
        assert!(
            bound.iter().all(|(tag, _)| *tag != b'E'),
            "an identical replacement replans as PostgreSQL does: {bound:?}"
        );
        assert!(
            bound.iter().any(|(tag, _)| *tag == b'2'),
            "stale descriptor refresh must publish BindComplete: {bound:?}"
        );
        assert_eq!(
            harness
                .query("SELECT n FROM pgwire_dml_stale_descriptor_target",)
                .unwrap()
                .rows(),
            &[] as &[Vec<crate::types::Value>]
        );
        harness.stop().await;
    });
}

#[test]
fn should_replan_prepared_dml_nonempty_result_format_refresh_across_identical_target_replacement() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        for sql in [
            "CREATE TABLE pgwire_dml_format_refresh_target (id INT PRIMARY KEY, n BIGINT)",
            "INSERT INTO pgwire_dml_format_refresh_target VALUES (1, 10)",
        ] {
            harness
                .cassie
                .execute_sql(&harness.session, sql, Vec::new())
                .expect(sql);
        }
        send_parameter_parse(
            &mut client,
            b"UPDATE pgwire_dml_format_refresh_target SET n = n + $1 WHERE id = 1 RETURNING n",
            &[20],
        )
        .await;
        send_statement_describe(&mut client).await;
        client.send(b'S', &[]).await;
        let described = client.through_ready().await;
        assert!(
            described.iter().all(|(tag, _)| *tag != b'E'),
            "Describe unexpectedly failed: {described:?}"
        );

        harness
            .cassie
            .execute_sql(
                &harness.session,
                "DROP TABLE pgwire_dml_format_refresh_target",
                Vec::new(),
            )
            .expect("drop format-refresh target");
        harness
            .cassie
            .execute_sql(
                &harness.session,
                "CREATE TABLE pgwire_dml_format_refresh_target (id INT PRIMARY KEY, n BIGINT)",
                Vec::new(),
            )
            .expect("replace format-refresh target");

        // Act
        send_bind(
            &mut client,
            &[1],
            &[Some(3_i64.to_be_bytes().to_vec())],
            &[0],
        )
        .await;
        client.send(b'S', &[]).await;
        let bound = client.through_ready().await;

        // Assert
        assert!(
            bound.iter().all(|(tag, _)| *tag != b'E'),
            "an identical replacement replans as PostgreSQL does: {bound:?}"
        );
        assert!(
            bound.iter().any(|(tag, _)| *tag == b'2'),
            "nonempty result-format refresh must publish BindComplete: {bound:?}"
        );
        assert_eq!(
            harness
                .query("SELECT n FROM pgwire_dml_format_refresh_target",)
                .unwrap()
                .rows(),
            &[] as &[Vec<crate::types::Value>]
        );
        harness.stop().await;
    });
}

#[test]
fn should_preserve_parameter_count_precedence_before_result_formats() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        send_parameter_parse(&mut client, b"SELECT $1::int", &[23]).await;
        send_bind(&mut client, &[], &[], &[0, 0, 0]).await;

        // Act
        client.send(b'S', &[]).await;
        let frames = client.through_ready().await;

        // Assert
        assert!(
            frames.iter().all(|(tag, _)| *tag != b'2'),
            "malformed Bind must not publish BindComplete: {frames:?}"
        );
        assert!(
            frames.iter().any(|(tag, body)| {
                *tag == b'E'
                    && body
                        .split(|byte| *byte == 0)
                        .any(|field| field == b"C08P01")
            }),
            "parameter count must precede result formats: {frames:?}"
        );
        harness.stop().await;
    });
}

#[test]
fn should_cancel_simple_query_before_implicit_commit() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_implicit_commit",
            WorkerBoundary::Before,
        );

        // Act
        client
            .simple(b"INSERT INTO wire_commit_rows VALUES (1)\0")
            .await;
        pause.wait().await;
        client.cancel(harness.address).await;
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert_eq!(
            messages.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"EZ",
            "a canceled implicit commit must send no success tag"
        );
        assert_eq!(
            harness
                .query("SELECT id FROM wire_commit_rows")
                .unwrap()
                .rows(),
            &[] as &[Vec<crate::types::Value>]
        );
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_send_no_tag_after_the_returned_rows_of_a_canceled_commit() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_implicit_commit",
            WorkerBoundary::Before,
        );

        // Act
        client
            .simple(b"INSERT INTO wire_commit_rows VALUES (1) RETURNING id\0")
            .await;
        pause.wait().await;
        client.cancel(harness.address).await;
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert_eq!(
            messages.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"TDEZ"
        );
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_cancel_standalone_execute_before_implicit_commit() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_standalone_ddl_commit",
            WorkerBoundary::Before,
        );

        // Act
        client
            .extended(b"ALTER TABLE wire_commit_rows ADD COLUMN extra INT")
            .await;
        pause.wait().await;
        client.cancel(harness.address).await;
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert!(harness.query("SELECT extra FROM wire_commit_rows").is_err());
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_cancel_sync_before_implicit_commit() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_implicit_commit",
            WorkerBoundary::Before,
        );

        // Act
        client
            .extended(b"INSERT INTO wire_commit_rows VALUES (1)")
            .await;
        pause.wait().await;
        client.cancel(harness.address).await;
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert_eq!(
            harness
                .query("SELECT id FROM wire_commit_rows")
                .unwrap()
                .rows(),
            &[] as &[Vec<crate::types::Value>]
        );
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_preserve_success_after_confirmed_implicit_commit() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_standalone_ddl_commit",
            WorkerBoundary::After,
        );

        // Act
        client
            .extended(b"ALTER TABLE wire_commit_rows ADD COLUMN extra INT")
            .await;
        pause.wait().await;
        client.cancel(harness.address).await;
        let cancellation = harness
            .cassie
            .runtime()
            .pgwire_query_is_canceled_for_test(client.process_id());
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_eq!(cancellation, Some(true));
        assert_idle(&messages);
        assert!(messages.iter().all(|(tag, _)| *tag != b'E'), "{messages:?}");
        assert!(messages
            .iter()
            .any(|(tag, body)| *tag == b'C' && body == b"ALTER TABLE\0"));
        assert_eq!(
            harness
                .query("SELECT extra FROM wire_commit_rows")
                .unwrap()
                .columns()[0]
                .name,
            "extra"
        );
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_stop_dispatch_on_an_established_pgwire_connection_after_shutdown() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;

        // Act
        harness.stop().await;
        let sent = write_frame(&mut client.socket, b'Q', b"SELECT 9\0").await;
        let next_tag = if sent.is_ok() {
            client.socket.read_u8().await.ok()
        } else {
            None
        };

        // Assert
        assert!(!matches!(next_tag, Some(b'T' | b'D' | b'C')));
    });
}

#[test]
fn should_drain_admitted_pgwire_dispatch_before_listener_shutdown_completes() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_simple_query",
            WorkerBoundary::After,
        );
        client.simple(b"SELECT 9\0").await;
        pause.wait().await;

        // Act
        harness.shutdown.request();
        while TcpStream::connect(harness.address).await.is_ok() {
            tokio::task::yield_now().await;
        }
        let draining = !harness.server.is_finished();
        pause.release();
        let completed = client.through_ready().await;
        let mut after = Vec::new();
        client.socket.read_to_end(&mut after).await.unwrap();
        harness.stop().await;

        // Assert
        assert!(
            draining,
            "listener returned while admitted cleanup was paused"
        );
        assert_row(&completed, b'9');
        assert_eq!(after.first(), Some(&b'E'));
        assert!(after.windows(7).any(|field| field == b"C57P01\0"));
    });
}

#[test]
fn should_cancel_disconnected_pgwire_query_without_releasing_its_worker_lease() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_simple_query",
            WorkerBoundary::Before,
        );
        client.simple(b"SELECT 1\0").await;
        let admission = pause.wait().await.unwrap().upgrade().unwrap();
        let process_id = client.process_id();

        // Act
        drop(client);
        let canceled = tokio::time::timeout(Duration::from_secs(3), async {
            while harness
                .cassie
                .runtime()
                .pgwire_query_is_canceled_for_test(process_id)
                != Some(true)
            {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let retained = admission.try_acquire().is_err();
        pause.release();
        let retired = admission.clone().acquire_owned().await.unwrap();

        // Assert
        assert!(
            canceled.is_ok(),
            "disconnect did not cancel the paused operation"
        );
        assert!(
            retained,
            "disconnect released an active worker's listener slot"
        );
        assert_eq!(retired.num_permits(), 1);
        harness.stop().await;
    });
}

#[test]
fn should_preserve_a_pipelined_frontend_frame_during_pgwire_execution() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_simple_query",
            WorkerBoundary::Before,
        );
        client.simple(b"SELECT 1\0").await;
        pause.wait().await;

        // Act
        client.simple(b"SELECT 2\0").await;
        pause.release();
        let first = client.through_ready().await;
        let second = client.through_ready().await;

        // Assert
        assert_row(&first, b'1');
        assert_row(&second, b'2');
        harness.stop().await;
    });
}

#[path = "wire_lifecycle_tests/local_sort_spill.rs"]
mod local_sort_spill;

#[path = "wire_lifecycle_tests/copy_write_pressure.rs"]
pub(super) mod copy_write_pressure;

#[path = "wire_lifecycle_tests/dml_precedence.rs"]
mod dml_precedence;

#[path = "wire_lifecycle_tests/slow_statement.rs"]
mod slow_statement;

#[path = "wire_lifecycle_tests/read_dispatch.rs"]
pub(super) mod read_dispatch;

#[path = "wire_lifecycle_tests/prepared_dispatch.rs"]
mod prepared_dispatch;

#[path = "wire_lifecycle_tests/database_copy.rs"]
mod database_copy;

#![allow(dead_code, unused_imports)]

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::future::{ready, Ready};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cassie::app::{Cassie, CassieError, CassieSession};
use cassie::catalog::{CollectionSchema, FieldMeta};
use cassie::config::{
    CassieRuntimeConfig, EmbeddingsRuntimeConfig, SelfHostedEmbeddingRuntimeConfig,
};
use cassie::pgwire::protocol::ServerMessage;
use cassie::planner::{logical, physical};
use cassie::rest::{documents, search};
use cassie::runtime::ExecutionMode;
use cassie::search::{bm25, tokenizer};
use cassie::sql::{binder, parameter_count, parameter_type_oids, parse_statement};
use cassie::types::{DataType, FieldSchema, Schema, Value};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_postgres::NoTls;
use uuid::Uuid;

use super::context::{BenchContext, QueryBreakdownMicros, ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES};
use super::pgwire_listener::{self, PgwireListener};

pub const PGWIRE_SIMPLE_QUERY: &str =
    "SELECT id, title FROM bench_documents ORDER BY id ASC LIMIT 20";
pub const PGWIRE_EXTENDED_QUERY: &str =
    "SELECT id, title FROM bench_documents WHERE title = $1 LIMIT 20";
pub const PGWIRE_MULTI_STATEMENT_COMPONENT_QUERY: &str =
    "SELECT id, title FROM bench_documents ORDER BY id ASC LIMIT 10";
const PGWIRE_MULTI_STATEMENT_QUERY: &str = "SELECT id, title FROM bench_documents ORDER BY id ASC LIMIT 10; SELECT id, title FROM bench_documents ORDER BY id ASC LIMIT 10";
pub const TIER4_MULTI_STATEMENT_COMPONENT_QUERY: &str =
    "SELECT id, title FROM bench_documents WHERE score = 1 LIMIT 10";
const TIER4_MULTI_STATEMENT_QUERY: &str = "SELECT id, title FROM bench_documents WHERE score = 1 LIMIT 10; SELECT id, title FROM bench_documents WHERE score = 1 LIMIT 10";
pub const PGWIRE_BINARY_QUERY: &str =
    "SELECT score, title FROM bench_documents WHERE score = $1 LIMIT 20";
const PGWIRE_FIXTURE_ROWS: u64 = 10_000;
const PGWIRE_RESULT_ROWS: u64 = 20;
const PGWIRE_CANCELLATION_DEADLINE: Duration = Duration::from_secs(5);

pub struct PgwireTransportBenchContext {
    cassie: Arc<Cassie>,
    client_config: Arc<tokio_postgres::Config>,
    client: Option<Mutex<tokio_postgres::Client>>,
    extended_statement: tokio_postgres::Statement,
    portal_statement: tokio_postgres::Statement,
    binary_client: Option<Mutex<BinaryPgwireClient>>,
    server: PgwireListener,
    connection: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Clone)]
struct PgwirePoolClient {
    client: Arc<Mutex<tokio_postgres::Client>>,
    statement: tokio_postgres::Statement,
    score: i32,
}

pub struct PgwireClientPool {
    clients: Vec<PgwirePoolClient>,
    connections: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for PgwireClientPool {
    fn drop(&mut self) {
        for connection in self.connections.drain(..) {
            connection.abort();
        }
    }
}

impl PgwireClientPool {
    #[must_use]
    pub async fn query(&self, client_count: usize) -> usize {
        assert!(client_count > 0, "pgwire client sweep must not be empty");
        assert!(
            client_count <= self.clients.len(),
            "pgwire client sweep exceeds the prepared pool"
        );
        let mut tasks = tokio::task::JoinSet::new();
        for client in self.clients.iter().take(client_count).cloned() {
            tasks.spawn(async move {
                let rows = client
                    .client
                    .lock()
                    .await
                    .query(&client.statement, &[&client.score])
                    .await
                    .expect("execute pooled pgwire query")
                    .len();
                assert_eq!(rows, 20, "pooled pgwire query result cardinality");
                rows
            });
        }

        let mut rows = 0usize;
        while let Some(result) = tasks.join_next().await {
            rows = rows.saturating_add(result.expect("pooled pgwire query task"));
        }
        std::hint::black_box(rows)
    }

    pub async fn shutdown(mut self) -> Result<(), CassieError> {
        self.clients.clear();
        let mut result = Ok(());
        for connection in &mut self.connections {
            result = result.and(shutdown_pgwire_driver(connection).await);
        }
        self.connections.clear();
        result
    }
}

impl Drop for PgwireTransportBenchContext {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.abort();
        }
    }
}

impl PgwireTransportBenchContext {
    #[cfg(test)]
    pub(crate) fn listener_address(&self) -> std::net::SocketAddr {
        (std::net::Ipv4Addr::LOCALHOST, self.server.port()).into()
    }

    #[cfg(test)]
    pub async fn start_for_listener(
        listener: tokio::net::TcpListener,
        cassie: Arc<Cassie>,
        config: &CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        start_pgwire_transport(listener, cassie, config).await
    }

    #[cfg(test)]
    pub async fn start_with_cancelled_driver(
        listener: tokio::net::TcpListener,
        cassie: Arc<Cassie>,
        config: &CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        let context = Self::start_for_listener(listener, cassie, config).await?;
        context.connection.as_ref().expect("pgwire driver").abort();
        Ok(context)
    }

    pub fn cassie(&self) -> Arc<Cassie> {
        self.cassie.clone()
    }

    fn client(&self) -> &Mutex<tokio_postgres::Client> {
        self.client.as_ref().expect("pgwire benchmark client")
    }

    fn binary_client(&self) -> &Mutex<BinaryPgwireClient> {
        self.binary_client
            .as_ref()
            .expect("binary pgwire benchmark client")
    }

    pub async fn shutdown(mut self) -> Result<(), CassieError> {
        let binary_result = match self.binary_client.take() {
            Some(binary_client) => binary_client.into_inner().shutdown().await,
            None => Ok(()),
        };
        drop(self.client.take());
        let connection_result = if let Some(connection) = &mut self.connection {
            let result = shutdown_pgwire_driver(connection).await;
            self.connection = None;
            result
        } else {
            Ok(())
        };
        let server_result = self.server.shutdown().await;
        binary_result.and(connection_result).and(server_result)
    }
}

async fn shutdown_pgwire_driver(
    connection: &mut tokio::task::JoinHandle<()>,
) -> Result<(), CassieError> {
    if let Ok(result) = tokio::time::timeout(Duration::from_secs(2), &mut *connection).await {
        result.map_err(|error| CassieError::Execution(error.to_string()))
    } else {
        connection.abort();
        let _ = connection.await;
        Err(CassieError::Execution(
            "pgwire benchmark client shutdown timed out".to_owned(),
        ))
    }
}

pub fn pgwire_simple_query(ctx: &BenchContext, sql: &str) -> Ready<usize> {
    let messages =
        cassie::pgwire::handlers::query::run_simple_query(&ctx.cassie, &ctx.session, sql, vec![]);
    ready(std::hint::black_box(messages.len()))
}

pub async fn pgwire_transport_context(
    label: &str,
    dataset_rows: usize,
) -> Result<PgwireTransportBenchContext, CassieError> {
    let ctx = super::context::unindexed_context(label, dataset_rows).await?;
    pgwire_transport_for_context(&ctx).await
}

pub async fn pgwire_transport_for_context(
    ctx: &BenchContext,
) -> Result<PgwireTransportBenchContext, CassieError> {
    let config = CassieRuntimeConfig::from_env()
        .map_err(|error| CassieError::Configuration(error.to_string()))?;
    pgwire_transport_for_context_with_config(ctx, &config).await
}

pub async fn pgwire_transport_for_context_with_config(
    ctx: &BenchContext,
    config: &CassieRuntimeConfig,
) -> Result<PgwireTransportBenchContext, CassieError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| CassieError::Execution(error.to_string()))?;
    start_pgwire_transport(listener, ctx.cassie.clone(), config).await
}

async fn start_pgwire_transport(
    listener: tokio::net::TcpListener,
    cassie: Arc<Cassie>,
    client_config: &CassieRuntimeConfig,
) -> Result<PgwireTransportBenchContext, CassieError> {
    let (server, client, connection, (extended_statement, portal_statement, binary_client)) =
        PgwireListener::start_with_setup(
            listener,
            Arc::clone(&cassie),
            client_config,
            async |client, port| {
                let extended_statement = client
                    .prepare(PGWIRE_EXTENDED_QUERY)
                    .await
                    .map_err(|error| CassieError::Execution(format!("{error:?}")))?;
                let portal_statement = client
                    .prepare(PGWIRE_EXTENDED_QUERY)
                    .await
                    .map_err(|error| CassieError::Execution(format!("{error:?}")))?;
                let binary_client = BinaryPgwireClient::connect(
                    port,
                    "root",
                    &client_config.database,
                    &client_config.password,
                )
                .await?;
                Ok((extended_statement, portal_statement, binary_client))
            },
        )
        .await?;
    Ok(PgwireTransportBenchContext {
        cassie,
        client_config: Arc::new(pgwire_listener::client_config(server.port(), client_config)),
        client: Some(Mutex::new(client)),
        extended_statement,
        portal_statement,
        binary_client: Some(Mutex::new(binary_client)),
        server,
        connection: Some(connection),
    })
}

pub async fn pgwire_transport_client_pool(
    ctx: &PgwireTransportBenchContext,
    client_count: usize,
) -> Result<PgwireClientPool, CassieError> {
    prepare_pgwire_client_pool(
        client_count,
        "SELECT id FROM bench_documents WHERE score >= $1 LIMIT 20",
        async || pgwire_listener::connect_client(&ctx.client_config).await,
    )
    .await
}

pub async fn prepare_pgwire_client_pool(
    client_count: usize,
    sql: &str,
    mut connect: impl AsyncFnMut() -> Result<
        (tokio_postgres::Client, tokio::task::JoinHandle<()>),
        CassieError,
    >,
) -> Result<PgwireClientPool, CassieError> {
    assert!(client_count > 0, "pgwire client pool must not be empty");
    let mut pool = PgwireClientPool {
        clients: Vec::with_capacity(client_count),
        connections: Vec::with_capacity(client_count),
    };
    let setup = async {
        for index in 0..client_count {
            let (client, connection) = connect().await?;
            pool.connections.push(connection);
            let statement = client
                .prepare(sql)
                .await
                .map_err(|error| CassieError::Execution(error.to_string()))?;
            pool.clients.push(PgwirePoolClient {
                client: Arc::new(Mutex::new(client)),
                statement,
                score: i32::try_from(index % 16).expect("benchmark score should fit i32"),
            });
        }
        Ok(())
    }
    .await;
    match setup {
        Ok(()) => Ok(pool),
        Err(error) => {
            let _ = pool.shutdown().await;
            Err(error)
        }
    }
}

pub async fn pgwire_transport_simple_query(ctx: &PgwireTransportBenchContext, sql: &str) -> usize {
    let client = ctx.client().lock().await;
    let rows = client
        .simple_query(sql)
        .await
        .expect("execute pgwire simple query")
        .into_iter()
        .filter(|message| matches!(message, tokio_postgres::SimpleQueryMessage::Row(_)))
        .count();
    std::hint::black_box(rows)
}

pub async fn pgwire_transport_extended_query(ctx: &PgwireTransportBenchContext) -> usize {
    let client = ctx.client().lock().await;
    let rows = client
        .query(&ctx.extended_statement, &[&"title-1"])
        .await
        .expect("execute persistent extended pgwire query");
    assert_eq!(rows.len(), 20, "extended query result cardinality");
    std::hint::black_box(rows.len())
}

pub async fn pgwire_transport_portal_fetch(ctx: &PgwireTransportBenchContext) -> usize {
    let statement = ctx.portal_statement.clone();
    let mut client = ctx.client().lock().await;
    let transaction = client
        .transaction()
        .await
        .expect("begin portal benchmark transaction");
    let portal = transaction
        .bind(&statement, &[&"title-1"])
        .await
        .expect("bind portal benchmark statement");
    let first = transaction
        .query_portal(&portal, 10)
        .await
        .expect("fetch first portal page");
    let second = transaction
        .query_portal(&portal, 10)
        .await
        .expect("fetch second portal page");
    assert_eq!(first.len(), 10, "first portal result cardinality");
    assert_eq!(second.len(), 10, "second portal result cardinality");
    assert_ordered_disjoint_portal_pages(&first, &second);
    drop(portal);
    transaction
        .rollback()
        .await
        .expect("rollback portal benchmark transaction");
    std::hint::black_box(2)
}

pub async fn pgwire_transport_cancellation(ctx: &PgwireTransportBenchContext) -> usize {
    let client = ctx.client().lock().await;
    let cancel_token = client.cancel_token();
    let (_pause, entered, resume) = cassie::runtime::pause_next_query_at_sleep_entry();
    let cancel = async {
        tokio::task::spawn_blocking(move || entered.recv_timeout(PGWIRE_CANCELLATION_DEADLINE))
            .await
            .expect("sleep-entry observer task")
            .expect("query reached the sleep boundary");
        let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", ctx.server.port()))
            .await
            .expect("connect cancellation socket");
        cancel_token
            .cancel_query_raw(&mut socket, NoTls)
            .await
            .expect("send pgwire cancellation request");
        let mut response = [0_u8; 1];
        assert_eq!(
            socket.read(&mut response).await.expect("cancellation EOF"),
            0,
            "cancel response is silent"
        );
        resume.send(()).expect("resume the canceled query");
    };
    // The server captures the pause on the benchmark's current-thread runtime.
    let (result, ()) = tokio::time::timeout(PGWIRE_CANCELLATION_DEADLINE, async {
        tokio::join!(client.simple_query("SELECT pg_sleep(30)"), cancel)
    })
    .await
    .expect("the active query is canceled promptly");
    let error = result.expect_err("the active query returns a cancellation error");
    assert_eq!(
        error.code().map(tokio_postgres::error::SqlState::code),
        Some("57014"),
        "pgwire cancellation SQLSTATE"
    );
    std::hint::black_box(1)
}

pub fn assert_pgwire_transport_evidence(
    ctx: &PgwireTransportBenchContext,
    before: &serde_json::Value,
    query_operations: u64,
) {
    assert!(query_operations > 0, "pgwire evidence requires operations");
    let after = ctx.cassie.metrics();
    assert_pgwire_read_bound(before, &after, query_operations);
    assert_pgwire_query_cleanup(&after);
}

fn assert_ordered_disjoint_portal_pages(
    first: &[tokio_postgres::Row],
    second: &[tokio_postgres::Row],
) {
    let ids = first
        .iter()
        .chain(second)
        .map(|row| row.get::<_, String>(0))
        .collect::<Vec<_>>();
    assert_eq!(
        ids.len(),
        usize::try_from(PGWIRE_RESULT_ROWS).expect("portal result count should fit usize"),
        "portal row total"
    );
    assert!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "portal pages must be ordered and disjoint"
    );
}

fn assert_pgwire_read_bound(
    before: &serde_json::Value,
    after: &serde_json::Value,
    query_operations: u64,
) {
    let collection_rows = metric_delta_at(before, after, "/read_paths/collection_scan_rows");
    let ordered_rows = metric_delta_at(before, after, "/read_paths/ordered_rows");
    let candidate_rows = collection_rows.saturating_add(ordered_rows);
    let per_operation_candidate_bound = PGWIRE_FIXTURE_ROWS
        .saturating_mul(2)
        .saturating_add(PGWIRE_RESULT_ROWS);
    let candidate_bound = per_operation_candidate_bound.saturating_mul(query_operations);
    assert!(
        candidate_rows <= candidate_bound,
        "pgwire portal candidate reads exceeded their bound: {candidate_rows} > {candidate_bound}"
    );

    let storage_reads = storage_reads(after).saturating_sub(storage_reads(before));
    let storage_bound = candidate_bound.saturating_mul(2);
    assert!(
        storage_reads <= storage_bound,
        "pgwire portal storage reads exceeded their bound: {storage_reads} > {storage_bound}"
    );
}

fn assert_pgwire_query_cleanup(metrics: &serde_json::Value) {
    assert_eq!(
        metric_at(metrics, "/runtime/running_queries"),
        0,
        "pgwire query cleanup"
    );
    assert_eq!(
        metric_at(metrics, "/runtime/active_operator_workers"),
        0,
        "pgwire worker cleanup"
    );
    assert_eq!(
        metric_at(metrics, "/query/current_accounted_memory_bytes"),
        0,
        "pgwire memory cleanup"
    );
    assert_eq!(
        metric_at(metrics, "/pgwire/portals"),
        0,
        "pgwire portal cleanup"
    );
    assert!(
        metric_at(metrics, "/query/peak_accounted_memory_bytes")
            <= u64::try_from(ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES)
                .expect("pgwire memory budget should fit u64"),
        "pgwire peak query memory bound"
    );
}

fn metric_delta_at(before: &serde_json::Value, after: &serde_json::Value, pointer: &str) -> u64 {
    metric_at(after, pointer).saturating_sub(metric_at(before, pointer))
}

fn metric_at(metrics: &serde_json::Value, pointer: &str) -> u64 {
    metrics
        .pointer(pointer)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_default()
}

fn storage_reads(metrics: &serde_json::Value) -> u64 {
    ["schema", "data", "temp", "default"]
        .into_iter()
        .map(|family| metric_at(metrics, &format!("/storage/{family}/reads")))
        .sum()
}

pub async fn pgwire_transport_multi_statement(ctx: &PgwireTransportBenchContext) -> usize {
    pgwire_transport_multi_statement_sql(ctx, PGWIRE_MULTI_STATEMENT_QUERY).await
}

pub async fn pgwire_transport_tier4_multi_statement(ctx: &PgwireTransportBenchContext) -> usize {
    pgwire_transport_multi_statement_sql(ctx, TIER4_MULTI_STATEMENT_QUERY).await
}

async fn pgwire_transport_multi_statement_sql(
    ctx: &PgwireTransportBenchContext,
    sql: &str,
) -> usize {
    let rows = pgwire_transport_simple_query(ctx, sql).await;
    assert_eq!(rows, 20, "multi-statement result cardinality");
    std::hint::black_box(2)
}

pub async fn pgwire_transport_binary_query(ctx: &PgwireTransportBenchContext) -> usize {
    ctx.binary_client().lock().await.query().await
}

pub async fn pgwire_transport_connection_churn(ctx: &PgwireTransportBenchContext) -> usize {
    let (client, connection) = pgwire_listener::connect_client(&ctx.client_config)
        .await
        .expect("connect churn pgwire client");
    let rows = client
        .simple_query("SELECT id FROM bench_documents WHERE score = 1 LIMIT 20")
        .await
        .expect("execute churn pgwire query")
        .into_iter()
        .filter(|message| matches!(message, tokio_postgres::SimpleQueryMessage::Row(_)))
        .count();
    close_pgwire_client(client, connection).await;
    std::hint::black_box(rows)
}

pub async fn pgwire_transport_concurrent_connections(
    ctx: &PgwireTransportBenchContext,
    concurrency: usize,
) -> usize {
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..concurrency.max(1) {
        let client_config = Arc::clone(&ctx.client_config);
        tasks.spawn(async move {
            let (client, connection) = pgwire_listener::connect_client(&client_config)
                .await
                .expect("connect concurrent pgwire client");
            let score = i32::try_from(index % 16).expect("benchmark score should fit i32");
            let rows = client
                .query(
                    "SELECT id FROM bench_documents WHERE score >= $1 LIMIT 20",
                    &[&score],
                )
                .await
                .expect("execute concurrent pgwire query")
                .len();
            close_pgwire_client(client, connection).await;
            rows
        });
    }

    let mut rows = 0usize;
    while let Some(result) = tasks.join_next().await {
        rows = rows.saturating_add(result.expect("pgwire connection task"));
    }
    std::hint::black_box(rows)
}

async fn close_pgwire_client(
    client: tokio_postgres::Client,
    connection: tokio::task::JoinHandle<()>,
) {
    drop(client);
    await_pgwire_connection(connection).await;
}

async fn await_pgwire_connection(mut connection: tokio::task::JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(2), &mut connection)
        .await
        .expect("pgwire benchmark client should close before its deadline")
        .expect("pgwire benchmark client connection task");
}

pub fn pgwire_prepared_statement_protocol_loop() -> usize {
    let messages = [
        "PARSE stmt|SELECT $1::INT AS value",
        "BIND stmt|7",
        "DESCRIBE stmt",
        "EXECUTE stmt",
        "SYNC",
    ];
    let mut decoded = 0usize;
    for message in messages {
        std::hint::black_box(cassie::pgwire::protocol::decode(message));
        decoded += 1;
    }
    std::hint::black_box(decoded)
}

pub fn pgwire_large_result_query(ctx: &BenchContext) -> Ready<usize> {
    pgwire_simple_query(
        ctx,
        "SELECT id, title, body, score FROM bench_documents ORDER BY id LIMIT 512",
    )
}

pub fn pgwire_connection_churn(ctx: &BenchContext) -> Ready<usize> {
    let session = ctx.cassie.create_session("benchmark", None);
    let messages = cassie::pgwire::handlers::query::run_simple_query(
        &ctx.cassie,
        &session,
        "SELECT id FROM bench_documents WHERE score = 1 LIMIT 20",
        vec![],
    );
    ready(std::hint::black_box(messages.len()))
}

pub fn pgwire_connection_pooling(ctx: &BenchContext) -> Ready<usize> {
    pgwire_simple_query(
        ctx,
        "SELECT id FROM bench_documents WHERE score = 1 LIMIT 20",
    )
}

pub async fn pgwire_concurrent_connections(ctx: &BenchContext, concurrency: usize) -> usize {
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..concurrency.max(1) {
        let cassie = ctx.cassie.clone();
        tasks.spawn(async move {
            let session = cassie.create_session("benchmark", None);
            cassie::pgwire::handlers::query::run_simple_query(
                &cassie,
                &session,
                "SELECT id FROM bench_documents WHERE score >= $1 LIMIT 20",
                vec![Value::Int64(
                    i64::try_from(index % 16).expect("benchmark score should fit i64"),
                )],
            )
            .len()
        });
    }

    let mut messages = 0usize;
    while let Some(result) = tasks.join_next().await {
        messages += result.expect("pgwire connection task");
    }
    std::hint::black_box(messages)
}

struct BinaryPgwireClient {
    stream: tokio::net::TcpStream,
}

impl BinaryPgwireClient {
    async fn connect(
        port: u16,
        user: &str,
        database: &str,
        password: &str,
    ) -> Result<Self, CassieError> {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        stream
            .write_all(&binary_startup_frame(user, database))
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        let authentication = read_binary_frame(&mut stream).await;
        assert_eq!(
            authentication.0, b'R',
            "binary startup authentication frame"
        );
        let authentication_code = i32::from_be_bytes(
            authentication.1[0..4]
                .try_into()
                .expect("binary authentication code"),
        );
        if authentication_code == 3 {
            stream
                .write_all(&binary_password_frame(password))
                .await
                .map_err(|error| CassieError::Execution(error.to_string()))?;
            stream
                .flush()
                .await
                .map_err(|error| CassieError::Execution(error.to_string()))?;
        } else {
            assert_eq!(authentication_code, 0, "binary authentication method");
        }
        loop {
            let frame = read_binary_frame(&mut stream).await;
            if frame.0 == b'R' {
                assert_eq!(
                    i32::from_be_bytes(
                        frame.1[0..4]
                            .try_into()
                            .expect("binary authentication success code")
                    ),
                    0,
                    "binary authentication success"
                );
            }
            if frame.0 == b'Z' {
                assert_eq!(frame.1, vec![b'I'], "binary startup ready state");
                break;
            }
        }

        stream
            .write_all(&binary_parse_frame())
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        stream
            .write_all(&binary_sync_frame())
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        stream
            .flush()
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        loop {
            if read_binary_frame(&mut stream).await.0 == b'Z' {
                break;
            }
        }
        Ok(Self { stream })
    }

    async fn query(&mut self) -> usize {
        self.stream
            .write_all(&binary_bind_frame())
            .await
            .expect("write binary bind");
        self.stream
            .write_all(&binary_execute_frame())
            .await
            .expect("write binary execute");
        self.stream
            .write_all(&binary_sync_frame())
            .await
            .expect("write binary sync");
        self.stream.flush().await.expect("flush binary query");

        let mut rows = 0usize;
        loop {
            let frame = read_binary_frame(&mut self.stream).await;
            if frame.0 == b'D' {
                assert_binary_result_row(&frame.1);
                rows = rows.saturating_add(1);
            }
            if frame.0 == b'Z' {
                assert_eq!(frame.1, vec![b'I'], "binary query ready state");
                break;
            }
        }
        assert_eq!(rows, 20, "binary extended result cardinality");
        std::hint::black_box(rows)
    }

    async fn shutdown(mut self) -> Result<(), CassieError> {
        self.stream
            .shutdown()
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))
    }
}

fn binary_startup_frame(user: &str, database: &str) -> Vec<u8> {
    let mut payload = b"\x00\x03\x00\x00user\0".to_vec();
    payload.extend_from_slice(user.as_bytes());
    payload.extend_from_slice(b"\0database\0");
    payload.extend_from_slice(database.as_bytes());
    payload.extend_from_slice(b"\0\0");
    let mut frame = Vec::with_capacity(payload.len() + 4);
    frame.extend_from_slice(
        &i32::try_from(payload.len() + 4)
            .expect("binary startup payload size must fit into i32")
            .to_be_bytes(),
    );
    frame.extend_from_slice(&payload);
    frame
}

fn binary_password_frame(password: &str) -> Vec<u8> {
    let mut payload = password.as_bytes().to_vec();
    payload.push(0);
    binary_frontend_frame(b'p', &payload)
}

fn binary_parse_frame() -> Vec<u8> {
    let mut payload = b"binary_bench_stmt\0".to_vec();
    payload.extend_from_slice(PGWIRE_BINARY_QUERY.as_bytes());
    payload.push(0);
    payload.extend_from_slice(&1_i16.to_be_bytes());
    payload.extend_from_slice(&23_i32.to_be_bytes());
    binary_frontend_frame(b'P', &payload)
}

fn binary_bind_frame() -> Vec<u8> {
    let mut payload = b"\0binary_bench_stmt\0".to_vec();
    payload.extend_from_slice(&1_i16.to_be_bytes());
    payload.extend_from_slice(&1_i16.to_be_bytes());
    payload.extend_from_slice(&1_i16.to_be_bytes());
    payload.extend_from_slice(&4_i32.to_be_bytes());
    payload.extend_from_slice(&1_i32.to_be_bytes());
    payload.extend_from_slice(&2_i16.to_be_bytes());
    payload.extend_from_slice(&1_i16.to_be_bytes());
    payload.extend_from_slice(&0_i16.to_be_bytes());
    binary_frontend_frame(b'B', &payload)
}

fn binary_execute_frame() -> Vec<u8> {
    let mut payload = b"\0".to_vec();
    payload.extend_from_slice(&0_i32.to_be_bytes());
    binary_frontend_frame(b'E', &payload)
}

fn binary_sync_frame() -> Vec<u8> {
    binary_frontend_frame(b'S', &[])
}

fn binary_frontend_frame(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 5);
    frame.push(tag);
    frame.extend_from_slice(
        &i32::try_from(payload.len() + 4)
            .expect("binary frontend payload size must fit into i32")
            .to_be_bytes(),
    );
    frame.extend_from_slice(payload);
    frame
}

async fn read_binary_frame(stream: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let mut tag = [0_u8; 1];
    stream
        .read_exact(&mut tag)
        .await
        .expect("read binary frame tag");
    let mut length = [0_u8; 4];
    stream
        .read_exact(&mut length)
        .await
        .expect("read binary frame length");
    let payload_length = usize::try_from(i32::from_be_bytes(length) - 4)
        .expect("binary frame length should be non-negative");
    let mut payload = vec![0_u8; payload_length];
    stream
        .read_exact(&mut payload)
        .await
        .expect("read binary frame payload");
    (tag[0], payload)
}

fn assert_binary_result_row(payload: &[u8]) {
    let field_count = i16::from_be_bytes(payload[0..2].try_into().expect("binary field count"));
    assert_eq!(field_count, 2, "binary benchmark result field count");
    let score_length = i32::from_be_bytes(payload[2..6].try_into().expect("binary score length"));
    assert_eq!(score_length, 4, "binary int4 result width");
}

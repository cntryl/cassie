//! A wire server with one query worker, for statements that have to wait.
use std::time::{Duration, Instant};

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

use super::support_pgwire as support;

pub const ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// Long enough for the statements that must finish, on a busy machine.
pub const SHORT_TIMEOUT: &str = "SET statement_timeout = 1000";

pub type Frames = Vec<(u8, Vec<u8>)>;

pub struct Connection {
    pub reader: BufReader<OwnedReadHalf>,
    pub writer: OwnedWriteHalf,
    pub backend: (i32, i32),
}

impl Connection {
    pub(super) async fn open(server: &support::PgwireServer) -> Self {
        let socket = TcpStream::connect(server.addr).await.expect("connect");
        let (read_half, mut writer) = socket.into_split();
        let mut reader = BufReader::new(read_half);
        let backend = support::complete_startup_with_backend_key(&mut reader, &mut writer).await;
        Self {
            reader,
            writer,
            backend,
        }
    }

    pub async fn send(&mut self, frames: Vec<Vec<u8>>) {
        support::write_frames(&mut self.writer, frames).await;
    }

    pub async fn ready(&mut self) -> Frames {
        support::read_frames_until_ready_within(&mut self.reader, ANSWER_LIMIT).await
    }

    pub async fn statement(&mut self, sql: &str) -> Frames {
        self.send(vec![support::simple_query_frame(sql)]).await;
        let frames = self.ready().await;
        assert_eq!(support::error_code(&frames), None, "{sql}: {frames:?}");
        frames
    }

    /// Reads until a frame whose tag is one of `ends`, or an error.
    pub async fn read_to(&mut self, ends: &[u8]) -> Frames {
        let mut frames = Vec::new();
        loop {
            let read = support::read_wire_frame(&mut self.reader);
            let frame = tokio::time::timeout(ANSWER_LIMIT, read)
                .await
                .expect("answer");
            let tag = frame.0;
            frames.push(frame);
            if tag == b'E' || ends.contains(&tag) {
                return frames;
            }
        }
    }
}

pub fn block_on<T>(scenario: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(scenario)
}

/// A server with a single query worker, after `setup` ran on the connection.
pub async fn start(setup: &[&str]) -> (Cassie, support::PgwireServer, Connection) {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    crate::support_sql::test_root_password().clone_into(&mut config.password);
    config.limits.max_query_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let server = support::spawn_server(cassie.clone()).await;
    let mut connection = Connection::open(&server).await;
    for sql in setup {
        connection.statement(sql).await;
    }
    (cassie, server, connection)
}

/// Waits until `queued` statements queue for a worker, or until a hang guard.
pub async fn queued_statements_become(cassie: &Cassie, queued: usize) -> bool {
    let hang_guard = Instant::now() + ANSWER_LIMIT;
    while cassie.runtime().queued_statement_count() != queued && Instant::now() < hang_guard {
        tokio::task::yield_now().await;
    }
    cassie.runtime().queued_statement_count() == queued
}

/// Whether a statement queues for a worker before the connection is answered.
pub async fn queues_for_a_worker(cassie: &Cassie, connection: &mut Connection) -> bool {
    tokio::select! {
        queued = queued_statements_become(cassie, 1) => queued,
        _ = connection.reader.fill_buf() => false,
    }
}

pub async fn send_cancel(server: &support::PgwireServer, (process_id, secret_key): (i32, i32)) {
    let mut socket = TcpStream::connect(server.addr).await.expect("connect");
    support::write_frames(
        &mut socket,
        vec![support::cancel_request_frame(process_id, secret_key)],
    )
    .await;
    let mut closed = Vec::new();
    tokio::time::timeout(ANSWER_LIMIT, socket.read_to_end(&mut closed))
        .await
        .expect("cancel request handled")
        .expect("read");
}

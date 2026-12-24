//! Wire sessions whose statement still waits while other sessions work.

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use std::future::Future;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

pub type Frames = Vec<(u8, Vec<u8>)>;

/// Longest wait for an answer or a state. It is shorter than the deadline of a
/// statement, so an answer within it does not come from a blocked statement
/// that ran out of time and made room.
const HANG_GUARD: Duration = Duration::from_secs(10);
const STATEMENT_DEADLINE_MS: u64 = 20_000;
/// Time between two cancel requests for a statement that did not end yet.
const CANCEL_INTERVAL: Duration = Duration::from_millis(50);

/// An in-memory server state that runs at most `max_query_workers` statements.
///
/// # Panics
/// Panics if the fixture cannot start.
#[must_use]
pub fn limited_cassie(max_query_workers: usize) -> Cassie {
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.max_query_workers = max_query_workers;
    config.limits.query_timeout_ms = STATEMENT_DEADLINE_MS;
    let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory fixture");
    cassie.startup().expect("fixture startup");
    cassie
}

/// Returns once `condition` holds, or `false` when it never does.
pub async fn reaches(mut condition: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while !condition() {
        if started.elapsed() >= HANG_GUARD {
            return false;
        }
        tokio::task::yield_now().await;
    }
    true
}

/// Fails the test instead of hanging when `answer` never comes.
///
/// # Panics
/// Panics if `answer` is not ready within the hang guard.
pub async fn answered<Answer>(what: &str, answer: impl Future<Output = Answer>) -> Answer {
    tokio::time::timeout(HANG_GUARD, answer)
        .await
        .unwrap_or_else(|_| panic!("{what} got no answer while another session waited"))
}

pub struct WaitingSession {
    addr: SocketAddr,
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    process_id: i32,
    secret_key: i32,
}

impl WaitingSession {
    /// # Panics
    /// Panics if the server does not complete a new connection.
    pub async fn connect(addr: SocketAddr) -> Self {
        answered("a new connection", async {
            let socket = TcpStream::connect(addr).await.expect("connect pgwire");
            let (mut reader, mut writer) = socket.into_split();
            let (process_id, secret_key) =
                wire::complete_startup_with_backend_key(&mut reader, &mut writer).await;
            Self {
                addr,
                reader,
                writer,
                process_id,
                secret_key,
            }
        })
        .await
    }

    /// Sends `frames` without reading an answer.
    pub async fn send(&mut self, frames: Vec<Vec<u8>>) {
        wire::write_frames(&mut self.writer, frames).await;
    }

    /// Reads the answer to the frames sent before, through `ReadyForQuery`.
    pub async fn answer(&mut self) -> Frames {
        answered(
            "a statement",
            wire::read_frames_until_ready(&mut self.reader),
        )
        .await
    }

    /// Runs one simple-query message to its end.
    pub async fn run(&mut self, sql: &str) -> Frames {
        self.send(vec![wire::simple_query_frame(sql)]).await;
        self.answer().await
    }

    /// Cancels the running statement and returns its answer. A request that
    /// arrives before the statement is registered has no effect, as in
    /// `PostgreSQL`, so the request is repeated until the statement ends.
    pub async fn cancel(&mut self) -> Frames {
        let request = wire::cancel_request_frame(self.process_id, self.secret_key);
        let addr = self.addr;
        let answer = wire::read_frames_until_ready(&mut self.reader);
        tokio::pin!(answer);
        answered("a canceled statement", async {
            loop {
                send_cancel(addr, &request).await;
                if let Ok(frames) = tokio::time::timeout(CANCEL_INTERVAL, answer.as_mut()).await {
                    return frames;
                }
            }
        })
        .await
    }
}

/// Returns after the server has handled the request and closed the socket.
async fn send_cancel(addr: SocketAddr, request: &[u8]) {
    let mut socket = TcpStream::connect(addr).await.expect("cancel socket");
    socket.write_all(request).await.expect("send cancel");
    socket.shutdown().await.expect("finish cancel");
    let received = socket.read(&mut [0_u8; 1]).await.expect("cancel handled");
    assert_eq!(received, 0, "a cancel request has no response body");
}

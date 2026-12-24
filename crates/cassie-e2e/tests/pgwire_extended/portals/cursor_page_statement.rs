//! Each page of a row-limited portal over a table is a statement: it waits for
//! a query worker and follows `statement_timeout`.
use std::time::{Duration, Instant};

use cassie::app::transport::portal::test_hooks::at_next_cursor_page;
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::controls::QueryExecutionControls;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

use super::support_pgwire as support;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

const SETUP: [&str; 2] = [
    "CREATE TABLE cursor_rows (id INT)",
    "INSERT INTO cursor_rows (id) VALUES (1), (2), (3)",
];

/// Long enough for the statements that must finish, on a busy machine.
const SHORT_TIMEOUT: &str = "SET statement_timeout = 1000";

type Frames = Vec<(u8, Vec<u8>)>;

/// The SQLSTATE and the number of rows of one answer.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    code: Option<String>,
    rows: usize,
}

fn answer(code: Option<&str>, rows: usize) -> Answer {
    Answer {
        code: code.map(str::to_string),
        rows,
    }
}

fn summary(frames: &[(u8, Vec<u8>)]) -> Answer {
    Answer {
        code: support::error_code(frames),
        rows: support::data_rows(frames).len(),
    }
}

struct Connection {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    backend: (i32, i32),
}

impl Connection {
    async fn open(server: &support::PgwireServer) -> Self {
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

    async fn send(&mut self, frames: Vec<Vec<u8>>) {
        support::write_frames(&mut self.writer, frames).await;
    }

    async fn ready(&mut self) -> Frames {
        support::read_frames_until_ready_within(&mut self.reader, ANSWER_LIMIT).await
    }

    async fn statement(&mut self, sql: &str) {
        self.send(vec![support::simple_query_frame(sql)]).await;
        let frames = self.ready().await;
        assert_eq!(support::error_code(&frames), None, "{sql}: {frames:?}");
    }

    /// Reads until a frame whose tag is one of `ends`.
    async fn read_to(&mut self, ends: &[u8]) -> Frames {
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

    /// Opens portal `p` over the table without running it.
    async fn open_portal(&mut self) {
        self.send(vec![
            support::parse_frame("", "SELECT id FROM cursor_rows"),
            support::bind_frame("p", "", &[]),
            support::flush_frame(),
        ])
        .await;
        let frames = self.read_to(b"2").await;
        assert_eq!(support::error_code(&frames), None, "{frames:?}");
    }

    /// Asks for one row of portal `p` and synchronizes.
    async fn send_last_page(&mut self) {
        self.send(vec![
            support::execute_limited_frame("p", 1),
            support::sync_frame(),
        ])
        .await;
    }

    /// Takes one row of portal `p` and leaves it open.
    async fn page(&mut self) -> Frames {
        self.send(vec![
            support::execute_limited_frame("p", 1),
            support::flush_frame(),
        ])
        .await;
        self.read_to(b"sC").await
    }
}

fn block_on<T>(scenario: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(scenario)
}

/// A server with a single query worker.
async fn start() -> (Cassie, support::PgwireServer, Connection) {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    crate::support_sql::test_root_password().clone_into(&mut config.password);
    config.limits.max_query_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let server = support::spawn_server(cassie.clone()).await;
    let mut connection = Connection::open(&server).await;
    for sql in SETUP {
        connection.statement(sql).await;
    }
    (cassie, server, connection)
}

/// Whether a statement queues for a worker before the connection is answered.
async fn queues_for_a_worker(cassie: &Cassie, connection: &mut Connection) -> bool {
    let hang_guard = Instant::now() + ANSWER_LIMIT;
    let queued = async {
        while cassie.runtime().queued_statement_count() == 0 && Instant::now() < hang_guard {
            tokio::task::yield_now().await;
        }
        cassie.runtime().queued_statement_count() > 0
    };
    tokio::select! {
        queued = queued => queued,
        _ = connection.reader.fill_buf() => false,
    }
}

async fn send_cancel(server: &support::PgwireServer, (process_id, secret_key): (i32, i32)) {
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

/// Holds a page until its deadline passes.
fn pause_until_timed_out(controls: &QueryExecutionControls) {
    let hang_guard = Instant::now() + Duration::from_secs(5);
    while !controls.is_timed_out() && Instant::now() < hang_guard {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn should_wait_for_a_worker_given_a_cursor_page_while_all_are_busy() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.open_portal().await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        connection.send_last_page().await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        drop(held);
        let page = connection.ready().await;
        server.stop().await;
        (queued, summary(&page))
    };

    let (queued, page) = block_on(scenario);

    // Assert
    assert!(
        queued,
        "page answered while every worker was busy: {page:?}"
    );
    assert_eq!(page, answer(None, 1));
}

#[test]
fn should_time_out_a_cursor_page_given_no_free_worker() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        connection.open_portal().await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        connection.send_last_page().await;
        let page = connection.ready().await;
        drop(held);
        connection.statement("SELECT id FROM cursor_rows").await;
        server.stop().await;
        summary(&page)
    };

    let page = block_on(scenario);

    // Assert
    assert_eq!(page, answer(Some("57014"), 0));
}

#[test]
fn should_stop_waiting_for_a_worker_given_a_canceled_cursor_page() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.open_portal().await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        connection.send_last_page().await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        send_cancel(&server, connection.backend).await;
        let page = connection.ready().await;
        drop(held);
        server.stop().await;
        (queued, summary(&page))
    };

    let (queued, page) = block_on(scenario);

    // Assert
    assert!(
        queued,
        "page answered while every worker was busy: {page:?}"
    );
    assert_eq!(page, answer(Some("57014"), 0));
}

#[test]
fn should_time_out_a_paused_cursor_page() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        connection.open_portal().await;
        at_next_cursor_page(&cassie, pause_until_timed_out);

        // Act
        connection.send_last_page().await;
        let page = connection.ready().await;
        server.stop().await;
        summary(&page)
    };

    let page = block_on(scenario);

    // Assert
    assert_eq!(page, answer(Some("57014"), 0));
}

#[test]
fn should_time_out_a_paused_cursor_page_given_an_earlier_page() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        connection.open_portal().await;
        let first = connection.page().await;
        at_next_cursor_page(&cassie, pause_until_timed_out);

        // Act
        connection.send_last_page().await;
        let second = connection.ready().await;
        server.stop().await;
        (summary(&first), summary(&second))
    };

    let (first, second) = block_on(scenario);

    // Assert
    assert_eq!(first, answer(None, 1));
    assert_eq!(second, answer(Some("57014"), 0));
}

#[test]
fn should_free_the_worker_given_a_suspended_cursor_page() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        connection.open_portal().await;

        // Act
        let first = connection.page().await;
        let worker_free = cassie.runtime().try_begin_running_query().is_some();
        let second = connection.page().await;
        connection.send_last_page().await;
        let third = connection.ready().await;
        server.stop().await;
        (
            worker_free,
            [summary(&first), summary(&second), summary(&third)],
        )
    };

    let (worker_free, pages) = block_on(scenario);

    // Assert
    assert!(worker_free);
    assert_eq!(pages, [answer(None, 1), answer(None, 1), answer(None, 1)]);
}

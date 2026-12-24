//! A `CALL` never reports a timeout or a cancel for a change that it stored.
//! Before the body publishes, the `CALL` fails and stores nothing; afterwards
//! it succeeds.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie::app::publication_hooks::{at_next_publication, PublicationPoint};
use cassie::app::Cassie;
use cassie::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use tokio::io::{AsyncReadExt as _, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

use super::support_pgwire as support;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

const SETUP: [&str; 3] = [
    "CREATE TABLE called_counters (id INT, v INT)",
    "INSERT INTO called_counters (id, v) VALUES (1, 1)",
    "CREATE PROCEDURE bump_counter(target INT) AS \
     \"UPDATE called_counters SET v = v + 1 WHERE id = $1\"",
];

const CALL: &str = "CALL bump_counter(1)";

#[derive(Debug, Clone, Copy)]
enum Protocol {
    Simple,
    Extended,
}

impl Protocol {
    fn call(self) -> Vec<Vec<u8>> {
        match self {
            Self::Simple => vec![support::simple_query_frame(CALL)],
            Self::Extended => vec![
                support::parse_frame("", CALL),
                support::bind_frame("", "", &[]),
                support::execute_frame(""),
                support::sync_frame(),
            ],
        }
    }
}

/// What a `CALL` answered and what the counter holds afterwards.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    code: Option<String>,
    counter: String,
}

fn outcome(code: Option<&str>, counter: &str) -> Outcome {
    Outcome {
        code: code.map(str::to_string),
        counter: counter.to_string(),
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

    async fn answer(&mut self) -> Vec<(u8, Vec<u8>)> {
        support::read_frames_until_ready_within(&mut self.reader, ANSWER_LIMIT).await
    }

    async fn statement(&mut self, sql: &str) -> Vec<(u8, Vec<u8>)> {
        self.send(vec![support::simple_query_frame(sql)]).await;
        let frames = self.answer().await;
        assert_eq!(support::error_code(&frames), None, "{sql}: {frames:?}");
        frames
    }

    /// Reads the answer of the `CALL` already sent, then the counter.
    async fn finish_call(&mut self) -> Outcome {
        let code = support::error_code(&self.answer().await);
        let rows = support::data_rows(&self.statement("SELECT v FROM called_counters").await);
        Outcome {
            code,
            counter: rows[0][0].clone().expect("counter"),
        }
    }

    async fn call(&mut self, protocol: Protocol) -> Outcome {
        self.send(protocol.call()).await;
        self.finish_call().await
    }
}

fn block_on<T>(scenario: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(scenario)
}

async fn start() -> (Cassie, support::PgwireServer, Connection) {
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let server = support::spawn_server(cassie.clone()).await;
    let mut connection = Connection::open(&server).await;
    for sql in SETUP {
        connection.statement(sql).await;
    }
    (cassie, server, connection)
}

async fn send_cancel(server: &support::PgwireServer, (process_id, secret_key): (i32, i32)) {
    let mut socket = TcpStream::connect(server.addr).await.expect("connect");
    let request = support::cancel_request_frame(process_id, secret_key);
    support::write_frames(&mut socket, vec![request]).await;
    let mut rest = Vec::new();
    tokio::time::timeout(ANSWER_LIMIT, socket.read_to_end(&mut rest))
        .await
        .expect("cancel request handled")
        .expect("cancel connection closed");
}

/// Moves the deadline of the first `CALL` into the past at `point`, then
/// repeats the `CALL` on the same connection.
fn call_past_its_deadline_at(
    point: PublicationPoint,
    protocol: Protocol,
) -> (bool, Outcome, Outcome) {
    block_on(async {
        let (cassie, server, mut connection) = start().await;
        let reached = Arc::new(AtomicBool::new(false));
        let hook_reached = Arc::clone(&reached);
        at_next_publication(&cassie, point, move |controls| {
            controls.deadline = Some(Instant::now());
            hook_reached.store(true, Ordering::SeqCst);
        });

        let interrupted = connection.call(protocol).await;
        let repeated = connection.call(protocol).await;
        server.stop().await;

        (reached.load(Ordering::SeqCst), interrupted, repeated)
    })
}

/// Cancels a `CALL` with a `CancelRequest` while it is held at `point`.
fn call_canceled_at(point: PublicationPoint, protocol: Protocol) -> Outcome {
    block_on(async {
        let (cassie, server, mut connection) = start().await;
        let (entered, reached) = tokio::sync::oneshot::channel();
        at_next_publication(&cassie, point, move |controls| {
            let _ = entered.send(());
            let hang_guard = Instant::now() + ANSWER_LIMIT;
            while !controls.is_canceled() && Instant::now() < hang_guard {
                std::thread::sleep(Duration::from_millis(1));
            }
        });

        connection.send(protocol.call()).await;
        tokio::time::timeout(ANSWER_LIMIT, reached)
            .await
            .expect("CALL reaches the hook")
            .expect("hook runs");
        send_cancel(&server, connection.backend).await;
        let canceled = connection.finish_call().await;
        server.stop().await;

        canceled
    })
}

#[test]
fn should_store_nothing_given_a_call_past_its_deadline_before_publication() {
    for protocol in [Protocol::Simple, Protocol::Extended] {
        // Arrange
        let point = PublicationPoint::Before;

        // Act
        let (reached, interrupted, repeated) = call_past_its_deadline_at(point, protocol);

        // Assert
        assert!(reached, "{protocol:?}");
        assert_eq!(interrupted, outcome(Some("57014"), "1"), "{protocol:?}");
        assert_eq!(repeated, outcome(None, "2"), "{protocol:?}");
    }
}

#[test]
fn should_store_nothing_given_a_call_canceled_before_publication() {
    for protocol in [Protocol::Simple, Protocol::Extended] {
        // Arrange
        let point = PublicationPoint::Before;

        // Act
        let canceled = call_canceled_at(point, protocol);

        // Assert
        assert_eq!(canceled, outcome(Some("57014"), "1"), "{protocol:?}");
    }
}

#[test]
fn should_report_success_given_a_call_past_its_deadline_after_publication() {
    for protocol in [Protocol::Simple, Protocol::Extended] {
        // Arrange
        let point = PublicationPoint::After;

        // Act
        let (reached, interrupted, repeated) = call_past_its_deadline_at(point, protocol);

        // Assert
        assert!(reached, "{protocol:?}");
        assert_eq!(interrupted, outcome(None, "2"), "{protocol:?}");
        assert_eq!(repeated, outcome(None, "3"), "{protocol:?}");
    }
}

#[test]
fn should_report_success_given_a_call_canceled_after_publication() {
    for protocol in [Protocol::Simple, Protocol::Extended] {
        // Arrange
        let point = PublicationPoint::After;

        // Act
        let canceled = call_canceled_at(point, protocol);

        // Assert
        assert_eq!(canceled, outcome(None, "2"), "{protocol:?}");
    }
}

#[test]
fn should_report_success_given_an_embedded_update_canceled_after_publication() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in SETUP {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    let cancellation = QueryCancellationHandle::new();
    let cancel_after_publication = cancellation.clone();
    at_next_publication(&cassie, PublicationPoint::After, move |_| {
        cancel_after_publication.cancel();
    });

    // Act
    let updated = cassie.execute_sql_with_cancellation_converted(
        &session,
        "UPDATE called_counters SET v = v + 1 WHERE id = $1 RETURNING v",
        vec![Value::Int64(1)],
        &cancellation,
        |result, _| Ok(result),
    );

    // Assert
    assert!(cancellation.is_canceled());
    assert_eq!(
        updated.expect("stored update").rows(),
        &[vec![Value::Int64(2)]]
    );
}

#[test]
fn should_apply_every_call_given_no_interruption() {
    // Arrange
    let protocols = [Protocol::Simple, Protocol::Extended];

    // Act
    let outcomes = block_on(async {
        let (_cassie, server, mut connection) = start().await;
        let mut outcomes = Vec::new();
        for protocol in protocols {
            outcomes.push(connection.call(protocol).await);
        }
        server.stop().await;
        outcomes
    });

    // Assert
    assert_eq!(outcomes, [outcome(None, "2"), outcome(None, "3")]);
}

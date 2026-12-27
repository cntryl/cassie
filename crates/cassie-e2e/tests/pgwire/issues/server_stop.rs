//! What a client receives when the server stops while its statement is active.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{answered, limited_cassie, reaches};
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use cassie::types::Value;
use cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

const HANG_GUARD: Duration = Duration::from_secs(10);
/// An `INSERT` that calls `pg_sleep` before it stores its row.
const SLOW_INSERT: &str = "INSERT INTO stopped SELECT 1 WHERE pg_sleep(0)::text = ''";

/// Sends `prepared` and waits for an answer to each of these frames. Then sends
/// `frames`, whose first statement calls `pg_sleep`, and requests the stop while
/// that statement runs. Returns the tag of every message the client still
/// receives, or the SQLSTATE of an error, and the stored ids.
fn stop_while_running(
    prepared: Vec<Vec<u8>>,
    frames: Vec<Vec<u8>>,
) -> (Vec<String>, Vec<Vec<Value>>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let outcome = runtime.block_on(async {
        let cassie = Arc::new(limited_cassie(2));
        execute(&cassie, "CREATE TABLE stopped (id INT PRIMARY KEY)");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let shutdown = Arc::new(Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            crate::support_sql::with_test_root_password(CassieRuntimeConfig::default()),
            Arc::clone(&shutdown),
        ));
        let mut socket = TcpStream::connect(address).await.expect("connect");
        let (mut reader, mut writer) = socket.split();
        wire::complete_startup(&mut reader, &mut writer).await;
        let answers = prepared.len();
        wire::write_frames(&mut writer, prepared).await;
        wire::write_frames(&mut writer, vec![wire::flush_frame()]).await;
        for _ in 0..answers {
            let answer = answered("a prepared step", wire::read_wire_frame(&mut reader)).await;
            assert_ne!(answer.0, b'E', "prepare the statement");
        }

        let (_pause, entered, resume) = pause_next_query_at_sleep_entry();
        wire::write_frames(&mut writer, frames).await;
        tokio::task::spawn_blocking(move || entered.recv_timeout(HANG_GUARD))
            .await
            .expect("observer task")
            .expect("the statement reaches pg_sleep");
        shutdown.request();
        resume.send(()).expect("resume the statement");

        let mut bytes = Vec::new();
        answered("the stopped session", reader.read_to_end(&mut bytes))
            .await
            .expect("the server closes the connection");
        answered("the server", server)
            .await
            .expect("server task")
            .expect("graceful stop");
        (
            messages(&bytes),
            execute(&cassie, "SELECT id FROM stopped ORDER BY id"),
        )
    });
    runtime.shutdown_background();
    outcome
}

fn execute(cassie: &Cassie, sql: &str) -> Vec<Vec<Value>> {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

/// The tag of each message in `bytes`, with the SQLSTATE of an error.
fn messages(mut bytes: &[u8]) -> Vec<String> {
    let mut messages = Vec::new();
    while let Some((&tag, rest)) = bytes.split_first() {
        let (length, rest) = rest.split_first_chunk::<4>().expect("message length");
        let length = usize::try_from(i32::from_be_bytes(*length)).expect("message length") - 4;
        let (payload, rest) = rest.split_at(length);
        let code = wire::error_code(&[(tag, payload.to_vec())]);
        messages.push(code.unwrap_or_else(|| char::from(tag).to_string()));
        bytes = rest;
    }
    messages
}

/// Refs #1874
#[test]
fn should_remove_a_queued_write_when_the_server_stops_before_a_worker_is_free() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            // Arrange
            let cassie = Arc::new(limited_cassie(1));
            execute(&cassie, "CREATE TABLE stopped (id INT PRIMARY KEY)");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind listener");
            let address = listener.local_addr().expect("listener address");
            let shutdown = Arc::new(Shutdown::new());
            let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                crate::support_sql::with_test_root_password(CassieRuntimeConfig::default()),
                Arc::clone(&shutdown),
            ));
            let mut socket = TcpStream::connect(address).await.expect("connect");
            let (mut reader, mut writer) = socket.split();
            answered("startup", wire::complete_startup(&mut reader, &mut writer)).await;
            let runtime = cassie.runtime();
            let held = runtime.try_begin_running_query().expect("sole worker");

            // Act
            wire::write_frames(
                &mut writer,
                vec![wire::simple_query_frame("INSERT INTO stopped VALUES (1)")],
            )
            .await;
            assert!(reaches(|| runtime.queued_statement_count() == 1).await);
            shutdown.request();
            let mut bytes = Vec::new();
            answered("the queued session", reader.read_to_end(&mut bytes))
                .await
                .expect("the server closes the connection");
            answered("the server", server)
                .await
                .expect("server task")
                .expect("graceful stop while capacity remains held");
            let queued_after_stop = runtime.queued_statement_count();
            let workers_after_stop = runtime.snapshot().runtime.running_queries;
            drop(held);
            let stored = execute(&cassie, "SELECT id FROM stopped");

            // Assert
            assert_eq!(messages(&bytes), ["57014", "Z", "57P01"]);
            assert_eq!(queued_after_stop, 0);
            assert_eq!(workers_after_stop, 1, "only the independent worker remains");
            assert_eq!(stored, [] as [Vec<Value>; 0]);
            assert_eq!(runtime.snapshot().runtime.running_queries, 0);
        });
}

/// Refs #2446.
#[test]
fn should_commit_a_write_whose_sync_arrived_before_the_server_stopped() {
    // Arrange
    let prepared = vec![
        wire::parse_frame("", SLOW_INSERT),
        wire::bind_frame("", "", &[]),
    ];
    let frames = vec![
        wire::execute_frame(""),
        wire::sync_frame(),
        wire::parse_frame("", "INSERT INTO stopped VALUES (2)"),
        wire::bind_frame("", "", &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ];

    // Act
    let (messages, stored) = stop_while_running(prepared, frames);

    // Assert
    assert_eq!(messages, ["C", "Z", "57P01"]);
    assert_eq!(stored, [[Value::Int64(1)]], "only the first statement ran");
}

/// Refs #2427.
#[test]
fn should_report_one_error_when_the_server_stops_before_a_later_statement() {
    // Arrange
    let message = format!("{SLOW_INSERT}; SELECT 5");

    // Act
    let (messages, stored) =
        stop_while_running(Vec::new(), vec![wire::simple_query_frame(&message)]);

    // Assert
    assert_eq!(messages, ["C", "57014", "Z", "57P01"]);
    assert_eq!(stored, [] as [Vec<Value>; 0], "rows of the message");
}

/// Refs #2446. A control: without a `Sync` nothing is committed.
#[test]
fn should_roll_back_a_write_without_a_sync_when_the_server_stops() {
    // Arrange
    let prepared = vec![
        wire::parse_frame("", SLOW_INSERT),
        wire::bind_frame("", "", &[]),
    ];
    let frames = vec![wire::execute_frame("")];

    // Act
    let (messages, stored) = stop_while_running(prepared, frames);

    // Assert
    assert_eq!(
        messages.last().map(String::as_str),
        Some("57P01"),
        "{messages:?}"
    );
    assert!(
        !messages.iter().any(|message| message == "Z"),
        "{messages:?}"
    );
    assert_eq!(stored, [] as [Vec<Value>; 0]);
}

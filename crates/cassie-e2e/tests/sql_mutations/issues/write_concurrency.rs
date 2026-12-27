//! Writes and commits beside a statement that is paused while it holds its locks.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{answered, limited_cassie, Frames, WaitingSession};
use cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

/// Shorter than the time after which a paused statement gives up by itself.
const WHILE_PAUSED: Duration = Duration::from_secs(5);
/// How long a new reader is given to start before the one before it ends.
const HANDOVER: Duration = Duration::from_millis(100);
/// A write that holds the locks of `held` while it is paused.
const PAUSED_WRITE: &str = "INSERT INTO held SELECT 9, 9 WHERE pg_sleep(0)::text = ''";
const SCHEMA: [&str; 4] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE other (id INT PRIMARY KEY, v INT)",
    "INSERT INTO held VALUES (1, 0)",
    "INSERT INTO other VALUES (1, 0)",
];

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");
    let output = runtime.block_on(scenario);
    runtime.shutdown_background();
    output
}

async fn session(addr: SocketAddr, statements: &[&str]) -> WaitingSession {
    let mut session = WaitingSession::connect(addr).await;
    for sql in statements {
        let frames = session.run(sql).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
    }
    session
}

/// Sends `sql` and returns once it is paused at its call of `pg_sleep`.
async fn pause(session: &mut WaitingSession, sql: &str) -> SyncSender<()> {
    let (_pause, entered, resume) = pause_next_query_at_sleep_entry();
    session.send(vec![wire::simple_query_frame(sql)]).await;
    answered(
        "the statement that pauses",
        tokio::task::spawn_blocking(move || entered.recv_timeout(Duration::from_secs(10))),
    )
    .await
    .expect("observer task")
    .expect("the statement reaches pg_sleep");
    resume
}

/// `None` while the statement is still waiting, otherwise its SQLSTATE or `ok`.
fn state(answer: Option<&Frames>) -> Option<String> {
    answer.map(|frames| wire::error_code(frames).unwrap_or_else(|| "ok".to_owned()))
}

/// Refs #2032.
#[test]
fn should_write_an_unrelated_table_while_another_write_is_paused() {
    // Arrange
    let scenario = async {
        let addr = wire::spawn_server(limited_cassie(4)).await.addr;
        let mut owner = session(addr, &SCHEMA).await;
        let mut writer = session(addr, &["SET statement_timeout = '2s'"]).await;
        let resume = pause(&mut owner, PAUSED_WRITE).await;

        writer
            .send(vec![wire::simple_query_frame(
                "UPDATE other SET v = 1 WHERE id = 1",
            )])
            .await;
        let answer = tokio::time::timeout(WHILE_PAUSED, writer.answer())
            .await
            .ok();
        resume.send(()).expect("resume the paused write");
        owner.answer().await;
        state(answer.as_ref())
    };

    // Act
    let outcome = run(scenario);

    // Assert
    assert_eq!(outcome.as_deref(), Some("ok"));
}

/// Refs #2032.
#[test]
fn should_write_in_another_database_while_a_write_is_paused() {
    // Arrange
    let scenario = async {
        let addr = wire::spawn_server(limited_cassie(4)).await.addr;
        let mut owner = session(addr, &SCHEMA).await;
        owner.run("CREATE DATABASE projections").await;
        let socket = TcpStream::connect(addr).await.expect("connect pgwire");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup_as(
            &mut reader,
            &mut writer,
            "root",
            "projections",
            crate::support_sql::test_root_password(),
        )
        .await;
        for sql in [
            "CREATE TABLE other (id INT PRIMARY KEY, v INT)",
            "INSERT INTO other VALUES (1, 0)",
            "SET statement_timeout = '2s'",
        ] {
            wire::write_frames(&mut writer, vec![wire::simple_query_frame(sql)]).await;
            let frames = wire::read_frames_until_ready_within(&mut reader, WHILE_PAUSED).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        let resume = pause(&mut owner, PAUSED_WRITE).await;

        let update = wire::simple_query_frame("UPDATE other SET v = 1 WHERE id = 1");
        wire::write_frames(&mut writer, vec![update]).await;
        let answer = tokio::time::timeout(WHILE_PAUSED, wire::read_frames_until_ready(&mut reader))
            .await
            .ok();
        resume.send(()).expect("resume the paused write");
        owner.answer().await;
        state(answer.as_ref())
    };

    // Act
    let outcome = run(scenario);

    // Assert
    assert_eq!(outcome.as_deref(), Some("ok"));
}

/// A second writer of the same table may run beside the first or wait for it. A wait
/// ends at the statement timeout and at a cancel request. Refs #2032.
#[test]
fn should_end_a_waiting_write_at_its_timeout_or_cancel_request() {
    // Arrange
    let cases = [false, true];

    // Act
    let outcomes = cases.map(|cancel| {
        run(async move {
            let addr = wire::spawn_server(limited_cassie(4)).await.addr;
            let mut owner = session(addr, &SCHEMA).await;
            let timeout = if cancel { "0" } else { "500ms" };
            let mut writer =
                session(addr, &[&format!("SET statement_timeout = '{timeout}'")]).await;
            let resume = pause(&mut owner, PAUSED_WRITE).await;
            writer
                .send(vec![wire::simple_query_frame(
                    "UPDATE held SET v = 1 WHERE id = 1",
                )])
                .await;
            let answer = if cancel {
                tokio::time::timeout(WHILE_PAUSED, writer.cancel())
                    .await
                    .ok()
            } else {
                tokio::time::timeout(WHILE_PAUSED, writer.answer())
                    .await
                    .ok()
            };
            resume.send(()).expect("resume the paused write");
            owner.answer().await;
            state(answer.as_ref())
        })
    });

    // Assert
    for outcome in &outcomes {
        assert!(
            matches!(outcome.as_deref(), Some("57014" | "ok")),
            "(timeout, cancel): {outcomes:?}"
        );
    }
}

/// Holds the reader that sends `SELECT pg_sleep(0)` once it runs, if it starts within
/// `HANDOVER`. Returns the sender that resumes it and, while it
/// is held back, what tells that it runs.
async fn next_reader(
    session: &mut WaitingSession,
) -> (SyncSender<()>, Option<(impl Sized, Receiver<()>)>) {
    let (pause, entered, resume) = pause_next_query_at_sleep_entry();
    session
        .send(vec![wire::simple_query_frame("SELECT pg_sleep(0)")])
        .await;
    let (entered, started) = tokio::task::spawn_blocking(move || {
        let started = entered.recv_timeout(HANDOVER).is_ok();
        (entered, started)
    })
    .await
    .expect("observer task");
    (resume, (!started).then_some((pause, entered)))
}

/// Readers hand the catalog lock to each other without a gap. The commit of a schema
/// change still gets its turn. Refs #2104.
#[test]
fn should_commit_a_schema_change_beside_statements_that_never_pause() {
    // Arrange
    let scenario = async {
        let addr = wire::spawn_server(limited_cassie(8)).await.addr;
        let mut migration = session(addr, &SCHEMA).await;
        for sql in ["BEGIN", "ALTER TABLE other ADD COLUMN extra INT"] {
            let frames = migration.run(sql).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        let mut readers = Vec::new();
        for _ in 0..4 {
            readers.push(session(addr, &[]).await);
        }
        let mut resume = pause(&mut readers[0], "SELECT pg_sleep(0)").await;
        migration
            .send(vec![wire::simple_query_frame("COMMIT")])
            .await;
        // These are answered after the server has taken up the COMMIT sent before them,
        // so that the COMMIT does not take the pause meant for a reader.
        let mut probe = session(addr, &[]).await;
        probe.run("SELECT 1").await;
        probe.run("SELECT 1").await;
        let commit = tokio::spawn(async move { migration.answer().await });

        // Act: each reader starts before the one before it ends, unless it is held back.
        let started = Instant::now();
        let mut running = 0;
        while !commit.is_finished() && started.elapsed() < WHILE_PAUSED {
            let next = (running + 1) % readers.len();
            let (next_resume, entered) = next_reader(&mut readers[next]).await;
            resume.send(()).expect("resume a reader");
            readers[running].answer().await;
            if let Some((_pause, entered)) = entered {
                tokio::task::spawn_blocking(move || entered.recv_timeout(Duration::from_secs(9)))
                    .await
                    .expect("observer task")
                    .expect("the held back reader runs");
            }
            running = next;
            resume = next_resume;
        }
        let committed = commit.is_finished();
        resume.send(()).expect("resume the last reader");
        readers[running].answer().await;
        let committed = if committed { commit.await.ok() } else { None };
        state(committed.as_ref())
    };

    // Act
    let outcome = run(scenario);

    // Assert
    assert_eq!(outcome.as_deref(), Some("ok"));
}

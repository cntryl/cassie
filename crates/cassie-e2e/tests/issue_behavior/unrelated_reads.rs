//! Reads beside a statement that runs for long and a session that waits for it.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{limited_cassie, reaches, WaitingSession};
use cassie::app::Cassie;
use std::net::SocketAddr;

const READS: usize = 100;

/// Runs `opening` in one session while another one sleeps, and then reads a row
/// by its key in a third one. Returns the first answer that is not the row.
async fn first_wrong_read(opening: [&str; 2]) -> Option<String> {
    let cassie = limited_cassie(4);
    let addr = wire::spawn_server(cassie.clone()).await.addr;
    let mut reader = session(
        addr,
        &[
            "CREATE TABLE keyed (id INT PRIMARY KEY, v TEXT)",
            "CREATE TABLE unrelated (id INT PRIMARY KEY)",
            "INSERT INTO keyed VALUES (1, 'a'), (2, 'b')",
            // A read that waits for the sleeping session ends with 57014.
            "SET statement_timeout = '2s'",
        ],
    )
    .await;
    let [before, statement] = opening;
    let mut opener = session(addr, &[before]).await;
    let mut sleeper = session(addr, &[]).await;
    start(&cassie, &mut sleeper, "SELECT pg_sleep(60)").await;
    start(&cassie, &mut opener, statement).await;

    let mut wrong = None;
    for _ in 0..READS {
        let frames = reader.run("SELECT v FROM keyed WHERE id = 2").await;
        if wire::data_rows(&frames) != [[Some("b".to_owned())]] {
            wrong = Some(wire::error_code(&frames).unwrap_or_else(|| "no row".to_owned()));
            break;
        }
    }
    sleeper.cancel().await;
    opener.answer().await;
    wrong
}

async fn session(addr: SocketAddr, statements: &[&str]) -> WaitingSession {
    let mut session = WaitingSession::connect(addr).await;
    for sql in statements {
        let frames = session.run(sql).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
    }
    session
}

/// Sends `sql` and returns once it got a query worker.
async fn start(cassie: &Cassie, session: &mut WaitingSession, sql: &str) {
    let admitted = || {
        cassie.metrics()["runtime"]["query_admission_permits"]
            .as_u64()
            .expect("admission counter")
    };
    let before = admitted();
    session.send(vec![wire::simple_query_frame(sql)]).await;
    assert!(reaches(|| admitted() > before).await, "must start: {sql}");
}

/// Refs #2001.
#[test]
fn should_answer_a_keyed_read_while_another_session_waits_for_a_long_statement() {
    // Arrange
    let openings = [
        [
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "SELECT v FROM keyed WHERE id = 1",
        ],
        ["SELECT 1", "CREATE TABLE added (id INT PRIMARY KEY)"],
        ["SELECT 1", "DROP TABLE unrelated"],
    ];

    // Act
    let servers = openings.map(|opening| {
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("wire runtime")
                .block_on(first_wrong_read(opening))
        })
    });
    let outcomes = servers.map(|server| server.join().expect("the scenario ends"));

    // Assert
    assert_eq!(
        outcomes,
        openings.map(|_| None),
        "reads beside {openings:?}"
    );
}

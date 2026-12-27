//! `pg_stat_activity`, `pg_blocking_pids` and `pg_stat_statements` over pgwire.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{answered, limited_cassie, reaches, Frames, WaitingSession};
use cassie::app::Cassie;
use cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::mpsc::SyncSender;
use std::time::Duration;
use tokio::net::TcpStream;

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");
    let output = runtime.block_on(scenario);
    runtime.shutdown_background();
    output
}

async fn server(max_query_workers: usize) -> (Cassie, SocketAddr) {
    let cassie = limited_cassie(max_query_workers);
    let addr = wire::spawn_server(cassie.clone()).await.addr;
    (cassie, addr)
}

/// The rows of `sql`, or its SQLSTATE as the only value.
fn answer(frames: &Frames) -> Vec<Vec<Option<String>>> {
    wire::error_code(frames).map_or_else(
        || wire::data_rows(frames),
        |code| vec![vec![Some(format!("error {code}"))]],
    )
}

fn row(values: &[&str]) -> Vec<Option<String>> {
    values
        .iter()
        .map(|value| Some((*value).to_owned()))
        .collect()
}

async fn backend_pid(session: &mut WaitingSession) -> String {
    let rows = answer(&session.run("SELECT pg_backend_pid()").await);
    rows[0][0].clone().expect("a process id")
}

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

/// Refs #2073.
#[test]
fn should_show_the_state_statement_as_well_as_start_times_of_each_session() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut observer = WaitingSession::connect(addr).await;
        let mut idle = WaitingSession::connect(addr).await;
        let mut open = WaitingSession::connect(addr).await;
        let mut active = WaitingSession::connect(addr).await;
        let pids = [
            backend_pid(&mut idle).await,
            backend_pid(&mut open).await,
            backend_pid(&mut active).await,
        ];
        idle.run("SELECT 'idle one'").await;
        open.run("BEGIN").await;
        open.run("SELECT 'open one'").await;
        let resume = pause(&mut active, "SELECT pg_sleep(0)").await;

        let mut seen = Vec::new();
        for pid in pids {
            let sql = format!(
                "SELECT state, query, xact_start IS NULL, backend_start IS NOT NULL, \
                 query_start IS NOT NULL, state_change IS NOT NULL, datname, usename \
                 FROM pg_stat_activity WHERE pid = {pid}"
            );
            seen.push(answer(&observer.run(&sql).await));
        }
        resume.send(()).expect("resume the statement");
        active.answer().await;
        seen
    };

    // Act
    let seen = run(scenario);

    // Assert
    let expected = [
        ["idle", "SELECT 'idle one'", "t"],
        ["idle in transaction", "SELECT 'open one'", "f"],
        ["active", "SELECT pg_sleep(0)", "f"],
    ]
    .map(|[state, query, no_transaction]| {
        vec![row(&[
            state,
            query,
            no_transaction,
            "t",
            "t",
            "t",
            "postgres",
            "root",
        ])]
    });
    assert_eq!(seen, expected);
}

/// Refs #2073.
#[test]
fn should_name_the_session_that_blocks_a_waiting_write() {
    // Arrange
    let scenario = async {
        let (cassie, addr) = server(4).await;
        let mut observer = WaitingSession::connect(addr).await;
        let mut owner = WaitingSession::connect(addr).await;
        let mut waiter = WaitingSession::connect(addr).await;
        observer
            .run("CREATE TABLE r (id INT PRIMARY KEY, v INT)")
            .await;
        observer.run("INSERT INTO r VALUES (1, 0)").await;
        let owner_pid = backend_pid(&mut owner).await;
        let waiter_pid = backend_pid(&mut waiter).await;
        owner.run("BEGIN").await;
        owner.run("UPDATE r SET v = 1 WHERE id = 1").await;
        waiter
            .send(vec![wire::simple_query_frame(
                "UPDATE r SET v = 2 WHERE id = 1",
            )])
            .await;
        let waits = || cassie.metrics()["transactions"]["unique_waiters"] == 1;
        assert!(reaches(waits).await, "the second write waits for the row");

        let sql = format!(
            "SELECT state, wait_event_type, pg_blocking_pids(pid) FROM pg_stat_activity \
             WHERE pid = {waiter_pid}"
        );
        let seen = answer(&observer.run(&sql).await);
        owner.run("ROLLBACK").await;
        waiter.answer().await;
        (seen, owner_pid)
    };

    // Act
    let (seen, owner_pid) = run(scenario);

    // Assert
    let blocking = format!("{{{owner_pid}}}");
    assert_eq!(seen, [row(&["active", "Lock", &blocking])]);
}

/// Refs #2073.
#[test]
fn should_show_the_activity_while_every_query_worker_is_busy() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(1).await;
        let mut observer = WaitingSession::connect(addr).await;
        let mut busy = WaitingSession::connect(addr).await;
        observer.run("SET statement_timeout = '2s'").await;
        let resume = pause(&mut busy, "SELECT pg_sleep(0)").await;

        let seen = answer(
            &observer
                .run("SELECT state FROM pg_stat_activity WHERE query = 'SELECT pg_sleep(0)'")
                .await,
        );
        resume.send(()).expect("resume the statement");
        busy.answer().await;
        seen
    };

    // Act
    let seen = run(scenario);

    // Assert
    assert_eq!(seen, [row(&["active"])]);
}

/// Refs #2073.
#[test]
fn should_hide_the_statements_of_other_sessions_from_an_ordinary_role() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut admin = WaitingSession::connect(addr).await;
        for sql in [
            "CREATE ROLE watcher LOGIN PASSWORD 'watcher-secret'",
            "GRANT CONNECT ON DATABASE postgres TO watcher",
            "SELECT 'private statement'",
        ] {
            let frames = admin.run(sql).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        let socket = TcpStream::connect(addr).await.expect("connect pgwire");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup_as(
            &mut reader,
            &mut writer,
            "watcher",
            "postgres",
            "watcher-secret",
        )
        .await;

        let sql = "SELECT usename, query FROM pg_stat_activity ORDER BY usename";
        wire::write_frames(&mut writer, vec![wire::simple_query_frame(sql)]).await;
        let frames =
            wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(10)).await;
        answer(&frames)
    };

    // Act
    let seen = run(scenario);

    // Assert
    assert_eq!(
        seen,
        [
            row(&["root", "<insufficient privilege>"]),
            row(&[
                "watcher",
                "SELECT usename, query FROM pg_stat_activity ORDER BY usename"
            ]),
        ]
    );
}

/// Refs #2073. The issue allows to move the totals into an issue of their own.
#[test]
fn should_total_the_calls_as_well_as_rows_of_a_normalized_statement() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut session = WaitingSession::connect(addr).await;
        for sql in [
            "CREATE TABLE counted (id INT PRIMARY KEY, v INT)",
            "INSERT INTO counted VALUES (1, 1), (2, 2)",
            "SELECT v FROM counted WHERE id = 1",
            "SELECT v FROM counted WHERE id = 2",
        ] {
            let frames = session.run(sql).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }

        answer(
            &session
                .run(
                    "SELECT calls, rows, total_exec_time >= 0, mean_exec_time >= 0, \
                     max_exec_time >= 0 FROM pg_stat_statements \
                     WHERE query LIKE 'SELECT v FROM counted%'",
                )
                .await,
        )
    };

    // Act
    let totals = run(scenario);

    // Assert
    assert_eq!(totals, [row(&["2", "2", "t", "t", "t"])]);
}

/// Refs #2073.
#[test]
fn should_remove_a_session_that_disconnects() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut observer = WaitingSession::connect(addr).await;
        let other = WaitingSession::connect(addr).await;
        let count = "SELECT count(*) FROM pg_stat_activity";
        let before = answer(&observer.run(count).await);
        drop(other);

        let mut after = before.clone();
        for _ in 0..500 {
            after = answer(&observer.run(count).await);
            if after != before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (before, after)
    };

    // Act
    let (before, after) = run(scenario);

    // Assert
    assert_eq!(before, [row(&["2"])]);
    assert_eq!(after, [row(&["1"])]);
}

/// Refs #2073.
#[test]
fn should_withhold_a_statement_that_carries_a_password() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut observer = WaitingSession::connect(addr).await;
        let mut other = WaitingSession::connect(addr).await;
        let pid = backend_pid(&mut other).await;
        let query = format!("SELECT query FROM pg_stat_activity WHERE pid = {pid}");
        other
            .run("CREATE ROLE holder LOGIN PASSWORD 'plain-secret'")
            .await;
        let password = answer(&observer.run(&query).await);
        let batch = "SELECT 0; ALTER ROLE holder PASSWORD 'batch-secret'";
        other.run(batch).await;
        let in_batch = answer(&observer.run(&query).await);
        other.run("SELECT 1 /* plain-secret */").await;
        let comment = answer(&observer.run(&query).await);
        let totals = answer(
            &observer
                .run("SELECT query FROM pg_stat_statements WHERE query LIKE '%secret%'")
                .await,
        );
        (password, in_batch, comment, totals)
    };

    // Act
    let (password, in_batch, comment, totals) = run(scenario);

    // Assert
    assert_eq!(password, [row(&["<statement text withheld>"])]);
    let batch_text = in_batch[0][0].clone().unwrap_or_default();
    assert!(!batch_text.contains("secret"), "{batch_text}");
    assert_eq!(comment, [row(&["SELECT 1"])]);
    assert_eq!(totals, Vec::<Vec<Option<String>>>::new());
}

/// Refs #2073.
#[test]
fn should_not_match_a_filter_on_a_hidden_statement() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut admin = WaitingSession::connect(addr).await;
        for sql in [
            "CREATE ROLE watcher LOGIN PASSWORD 'watcher-secret'",
            "GRANT CONNECT ON DATABASE postgres TO watcher",
            "SELECT 'private statement'",
        ] {
            let frames = admin.run(sql).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        let socket = TcpStream::connect(addr).await.expect("connect pgwire");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup_as(
            &mut reader,
            &mut writer,
            "watcher",
            "postgres",
            "watcher-secret",
        )
        .await;
        let mut seen = Vec::new();
        for sql in [
            "SELECT pid FROM pg_stat_activity WHERE query LIKE '%private%' AND usename = 'root'",
            "SELECT calls FROM pg_stat_statements WHERE query LIKE 'CREATE%'",
            "SELECT state, wait_event, query_start FROM pg_stat_activity WHERE usename = 'root'",
        ] {
            wire::write_frames(&mut writer, vec![wire::simple_query_frame(sql)]).await;
            let frames =
                wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(10)).await;
            seen.push(answer(&frames));
        }
        seen
    };

    // Act
    let seen = run(scenario);

    // Assert
    assert_eq!(seen, [vec![], vec![], vec![vec![None, None, None]]]);
}

/// Refs #2073.
#[test]
fn should_show_an_open_transaction_as_well_as_a_failed_one() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut observer = WaitingSession::connect(addr).await;
        let mut other = WaitingSession::connect(addr).await;
        let pid = backend_pid(&mut other).await;
        let query =
            format!("SELECT state, xact_start IS NULL FROM pg_stat_activity WHERE pid = {pid}");
        let mut states = Vec::new();
        for sql in ["BEGIN", "SELECT 1 / 0", "ROLLBACK"] {
            other.run(sql).await;
            states.extend(answer(&observer.run(&query).await));
        }
        states
    };

    // Act
    let states = run(scenario);

    // Assert
    assert_eq!(
        states,
        [
            row(&["idle in transaction", "f"]),
            row(&["idle in transaction (aborted)", "f"]),
            row(&["idle", "t"]),
        ]
    );
}

/// Refs #2073.
#[test]
fn should_count_a_portal_that_is_read_in_pages_as_one_call() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut session = WaitingSession::connect(addr).await;
        for sql in [
            "CREATE TABLE paged (id INT PRIMARY KEY)",
            "INSERT INTO paged VALUES (1), (2), (3), (4), (5)",
        ] {
            let frames = session.run(sql).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        session
            .send(vec![
                wire::parse_frame("", "SELECT id FROM paged WHERE id > $1"),
                wire::bind_frame("", "", &["0"]),
                wire::execute_limited_frame("", 2),
                wire::execute_limited_frame("", 2),
                wire::execute_limited_frame("", 2),
                wire::sync_frame(),
            ])
            .await;
        let pages = session.answer().await;
        assert_eq!(wire::data_rows(&pages).len(), 5);
        answer(
            &session
                .run("SELECT query, calls, rows FROM pg_stat_statements WHERE query LIKE 'SELECT id FROM paged%'")
                .await,
        )
    };

    // Act
    let totals = run(scenario);

    // Assert
    assert_eq!(
        totals,
        [row(&["SELECT id FROM paged WHERE id > $1", "1", "5"])]
    );
}

/// Refs #2073.
#[test]
fn should_count_the_rows_of_a_copy() {
    // Arrange
    let scenario = async {
        let (_cassie, addr) = server(4).await;
        let mut session = WaitingSession::connect(addr).await;
        session.run("CREATE TABLE copied (id INT)").await;
        session
            .send(vec![
                wire::simple_query_frame("COPY copied FROM STDIN"),
                wire::copy_data_frame(b"1\n2\n3\n"),
                wire::copy_done_frame(),
            ])
            .await;
        let copied = session.answer().await;
        assert_eq!(wire::error_code(&copied), None);
        answer(
            &session
                .run("SELECT query, calls, rows FROM pg_stat_statements WHERE query LIKE 'COPY%'")
                .await,
        )
    };

    // Act
    let totals = run(scenario);

    // Assert
    assert_eq!(totals, [row(&["COPY copied FROM STDIN", "1", "3"])]);
}

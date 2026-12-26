//! Sessions of a server whose only query worker is busy.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{answered, limited_cassie, reaches, Frames, WaitingSession};
use cassie::app::Cassie;
use cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry;
use std::future::Future;
use std::sync::mpsc::SyncSender;
use std::time::Duration;

const HANG_GUARD: Duration = Duration::from_secs(10);

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");
    let output = runtime.block_on(scenario);
    runtime.shutdown_background();
    output
}

/// Sends `sql` and returns once it holds the worker at its call of `pg_sleep`,
/// where it stays until the returned sender resumes it.
async fn hold_the_worker(session: &mut WaitingSession, sql: &str) -> SyncSender<()> {
    let (_pause, entered, resume) = pause_next_query_at_sleep_entry();
    session.send(vec![wire::simple_query_frame(sql)]).await;
    answered(
        "the statement that holds the worker",
        tokio::task::spawn_blocking(move || entered.recv_timeout(HANG_GUARD)),
    )
    .await
    .expect("observer task")
    .expect("the statement reaches pg_sleep");
    resume
}

/// Statements that got a query worker so far.
fn admitted(cassie: &Cassie) -> u64 {
    cassie.metrics()["runtime"]["query_admission_permits"]
        .as_u64()
        .expect("admission counter")
}

/// The SQLSTATE of every `ErrorResponse`.
fn errors(frames: &Frames) -> Vec<String> {
    frames
        .iter()
        .filter(|(tag, _)| *tag == b'E')
        .flat_map(|(_, payload)| wire::parse_error_fields(payload))
        .filter_map(|(field, value)| (field == 'C').then_some(value))
        .collect()
}

/// Refs #2236.
#[test]
fn should_answer_transaction_commands_of_an_idle_session_while_all_workers_are_busy() {
    // Arrange
    let commands = ["ROLLBACK", "COMMIT", "BEGIN"];

    // Act
    let outcomes = commands.map(|command| {
        run(async {
            let addr = wire::spawn_server(limited_cassie(1)).await.addr;
            let mut busy = WaitingSession::connect(addr).await;
            let mut idle = WaitingSession::connect(addr).await;
            // A command that waits for the worker ends with 57014.
            idle.run("SET statement_timeout = '2s'").await;
            let resume = hold_the_worker(&mut busy, "SELECT pg_sleep(0)").await;
            let answer = idle.run(command).await;
            resume.send(()).expect("resume the busy session");
            busy.answer().await;
            errors(&answer)
        })
    });

    // Assert
    assert_eq!(
        outcomes,
        commands.map(|_| Vec::<String>::new()),
        "{commands:?}"
    );
}

/// Refs #2427.
#[test]
fn should_roll_a_message_back_when_its_later_statement_is_canceled() {
    // Arrange
    let message = "INSERT INTO log SELECT 1 WHERE pg_sleep(0)::text = ''; SELECT 5";
    let scenario = async {
        let cassie = limited_cassie(1);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut session = WaitingSession::connect(addr).await;
        let mut other = WaitingSession::connect(addr).await;
        session.run("CREATE TABLE log (id INT PRIMARY KEY)").await;

        // The other session gets the worker between two statements of the message.
        let resume = hold_the_worker(&mut session, message).await;
        let before = admitted(&cassie);
        other
            .send(vec![wire::simple_query_frame("SELECT pg_sleep(30)")])
            .await;
        assert!(reaches(|| cassie.runtime().queued_statement_count() == 1).await);
        resume.send(()).expect("resume the message");
        let waits = reaches(|| {
            admitted(&cassie) == before + 1 && cassie.runtime().queued_statement_count() == 1
        });
        assert!(waits.await, "SELECT 5 must wait for the worker");

        let canceled = session.cancel().await;
        other.cancel().await;
        let stored = wire::data_rows(&session.run("SELECT count(*) FROM log").await);
        let (_, status) = canceled.last().expect("ReadyForQuery").clone();
        (errors(&canceled), status, stored)
    };

    // Act
    let (errors, status, stored) = run(scenario);

    // Assert
    assert_eq!(errors, ["57014"], "errors for one canceled message");
    assert_eq!(status, b"I", "transaction status after the message");
    assert_eq!(stored, [[Some("0".to_owned())]], "rows of the message");
}

/// A waiting statement that is canceled or times out takes no worker with it, and the
/// ones behind it still run. Refs #1874.
#[test]
fn should_keep_the_worker_available_when_waiting_statements_give_up() {
    // Arrange
    let scenario = async {
        let cassie = limited_cassie(1);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut busy = WaitingSession::connect(addr).await;
        let mut canceled = WaitingSession::connect(addr).await;
        let mut expiring = WaitingSession::connect(addr).await;
        let mut waiting = WaitingSession::connect(addr).await;
        expiring.run("SET statement_timeout = '500ms'").await;
        let resume = hold_the_worker(&mut busy, "SELECT pg_sleep(0)").await;
        for session in [&mut canceled, &mut expiring, &mut waiting] {
            session
                .send(vec![wire::simple_query_frame("SELECT 1")])
                .await;
        }
        assert!(reaches(|| cassie.runtime().queued_statement_count() == 3).await);

        let canceled = errors(&canceled.cancel().await);
        let expired = errors(&expiring.answer().await);
        resume.send(()).expect("resume the busy session");
        busy.answer().await;
        let served = wire::data_rows(&waiting.answer().await);
        let later = wire::data_rows(&busy.run("SELECT 2").await);
        let queued = cassie.runtime().queued_statement_count();
        (canceled, expired, served, later, queued)
    };

    // Act
    let (canceled, expired, served, later, queued) = run(scenario);

    // Assert
    assert_eq!(canceled, ["57014"]);
    assert_eq!(expired, ["57014"]);
    assert_eq!(served, [[Some("1".to_owned())]]);
    assert_eq!(later, [[Some("2".to_owned())]]);
    assert_eq!(queued, 0);
}

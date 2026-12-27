//! Each page of a row-limited portal over a table is a statement: it waits for
//! a query worker and follows `statement_timeout`.
use std::time::{Duration, Instant};

use cassie::app::transport::portal::test_hooks::at_next_cursor_page;
use cassie::app::Cassie;
use cassie_runtime::controls::QueryExecutionControls;

use super::single_worker::{
    block_on, queues_for_a_worker, send_cancel, Connection, Frames, SHORT_TIMEOUT,
};
use super::support_pgwire as support;

const SETUP: [&str; 2] = [
    "CREATE TABLE cursor_rows (id INT)",
    "INSERT INTO cursor_rows (id) VALUES (1), (2), (3)",
];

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

/// Opens portal `p` over the table without running it.
async fn open_portal(connection: &mut Connection) {
    connection
        .send(vec![
            support::parse_frame("", "SELECT id FROM cursor_rows"),
            support::bind_frame("p", "", &[]),
            support::flush_frame(),
        ])
        .await;
    let frames = connection.read_to(b"2").await;
    assert_eq!(support::error_code(&frames), None, "{frames:?}");
}

/// Asks for one row of portal `p` and synchronizes.
async fn send_last_page(connection: &mut Connection) {
    connection
        .send(vec![
            support::execute_limited_frame("p", 1),
            support::sync_frame(),
        ])
        .await;
}

/// Takes one row of portal `p` and leaves it open.
async fn next_page(connection: &mut Connection) -> Frames {
    connection
        .send(vec![
            support::execute_limited_frame("p", 1),
            support::flush_frame(),
        ])
        .await;
    connection.read_to(b"sC").await
}

async fn start() -> (Cassie, support::PgwireServer, Connection) {
    super::single_worker::start(&SETUP).await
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
        open_portal(&mut connection).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_last_page(&mut connection).await;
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
        open_portal(&mut connection).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_last_page(&mut connection).await;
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
        open_portal(&mut connection).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_last_page(&mut connection).await;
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
        open_portal(&mut connection).await;
        at_next_cursor_page(&cassie, pause_until_timed_out);

        // Act
        send_last_page(&mut connection).await;
        let page = connection.ready().await;
        server.stop().await;
        summary(&page)
    };

    let page = block_on(scenario);

    // Assert
    assert_eq!(page, answer(Some("57014"), 0));
}

/// Refs #1867
#[test]
fn should_time_out_a_resumed_cursor_page_and_recover_at_its_savepoint() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement("BEGIN").await;
        connection.statement("SAVEPOINT before_portal").await;
        open_portal(&mut connection).await;
        send_last_page(&mut connection).await;
        let first = connection.ready().await;
        assert!(first.iter().any(|(tag, _)| *tag == b's'));
        connection.statement(SHORT_TIMEOUT).await;
        at_next_cursor_page(&cassie, pause_until_timed_out);

        // Act
        send_last_page(&mut connection).await;
        let second = connection.ready().await;
        let worker_released = cassie.runtime().try_begin_running_query().is_some();
        let recovered = connection
            .statement("ROLLBACK TO SAVEPOINT before_portal")
            .await;
        connection.statement("SET statement_timeout = 0").await;
        let following = connection
            .statement("SELECT COUNT(*) FROM cursor_rows")
            .await;
        let ended = connection.statement("COMMIT").await;

        // Assert
        assert_eq!(summary(&first), answer(None, 1));
        assert_eq!(summary(&second), answer(Some("57014"), 0));
        assert_eq!(
            second.last().map(|(_, body)| body.as_slice()),
            Some(&b"E"[..])
        );
        assert!(worker_released);
        assert_eq!(
            recovered.last().map(|(_, body)| body.as_slice()),
            Some(&b"T"[..])
        );
        assert_eq!(support::data_rows(&following), [vec![Some("3".to_owned())]]);
        assert_eq!(
            ended.last().map(|(_, body)| body.as_slice()),
            Some(&b"I"[..])
        );
        server.stop().await;
    };
    block_on(scenario);
}

#[test]
fn should_free_the_worker_given_a_suspended_cursor_page() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        open_portal(&mut connection).await;

        // Act
        let first = next_page(&mut connection).await;
        let worker_free = cassie.runtime().try_begin_running_query().is_some();
        let second = next_page(&mut connection).await;
        send_last_page(&mut connection).await;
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

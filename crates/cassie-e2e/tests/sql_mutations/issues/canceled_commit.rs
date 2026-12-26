use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{limited_cassie, WaitingSession};
use std::time::Instant;

const TRIES: u32 = 60;
const UPDATE: &str = "UPDATE t SET n = n + 1";

/// Whether an answer holds the tag of a successful `UPDATE`, and whether it holds an error.
fn outcome(frames: &[(u8, Vec<u8>)]) -> (bool, bool) {
    let has = |kind: u8| frames.iter().any(|(tag, _)| *tag == kind);
    (has(b'C'), has(b'E'))
}

/// The first attempt whose answer holds a success tag and an error.
async fn first_contradiction(update: &str) -> Option<u32> {
    let server = wire::spawn_server(limited_cassie(4)).await;
    let mut session = WaitingSession::connect(server.addr).await;
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t SELECT g, 0 FROM generate_series(1, 10000) AS s(g)",
    ] {
        assert_eq!(outcome(&session.run(sql).await), (true, false), "{sql}");
    }
    let started = Instant::now();
    session.run(update).await;
    let whole = started.elapsed();
    for attempt in 0..TRIES {
        session.send(vec![wire::simple_query_frame(update)]).await;
        // The requests cover the statement from its start to its end.
        tokio::time::sleep(whole * (attempt % 20) / 20).await;
        if outcome(&session.cancel().await) == (true, true) {
            return Some(attempt);
        }
    }
    None
}

/// The tag is sent before the commit. A cancel request that arrives in between gives
/// `UPDATE 10000`, then `57014`, and no row is changed. `PostgreSQL` sends the tag after the
/// commit, so its answer holds one of the two.
#[test]
fn should_not_report_a_canceled_update_as_done() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // Act
    let contradiction = runtime.block_on(first_contradiction(UPDATE));

    // Assert
    assert_eq!(
        contradiction, None,
        "this attempt was answered with a success tag and an error"
    );
}

/// The rows are sent before the commit, the tag is not: `PostgreSQL` ends the answer with the
/// error alone.
#[test]
fn should_not_report_a_canceled_update_with_returned_rows_as_done() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let update = format!("{UPDATE} RETURNING id");

    // Act
    let contradiction = runtime.block_on(first_contradiction(&update));

    // Assert
    assert_eq!(
        contradiction, None,
        "this attempt was answered with a success tag and an error"
    );
}

use std::time::Duration;

use super::support_pgwire as support;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

type Frames = Vec<(u8, Vec<u8>)>;

const SETUP: [&str; 2] = [
    "CREATE TABLE probe_t (id INT PRIMARY KEY, v TEXT)",
    "INSERT INTO probe_t (id, v) VALUES (1, 'a'), (2, 'b'), (3, 'c')",
];

fn run_batch(label: &str, batch: Vec<Vec<u8>>) -> Frames {
    let path = support::data_dir(label);
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in SETUP {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("setup sql");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let answer = runtime.block_on(async {
        let server = support::spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (read_half, mut writer) = socket.split();
        let mut reader = tokio::io::BufReader::new(read_half);
        support::complete_startup(&mut reader, &mut writer).await;
        support::write_frames(&mut writer, batch).await;
        let answer = support::read_frames_until_ready_within(&mut reader, ANSWER_LIMIT).await;
        server.stop().await;
        answer
    });
    let _ = std::fs::remove_dir_all(path);
    answer
}

fn kinds(frames: &Frames) -> String {
    frames
        .iter()
        .map(|(tag, _)| char::from(*tag).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn command_tags(frames: &Frames) -> Vec<String> {
    frames
        .iter()
        .filter(|(tag, _)| *tag == b'C')
        .map(|(_, payload)| String::from_utf8_lossy(&payload[..payload.len() - 1]).into_owned())
        .collect()
}

const SELECT_ALL: &str = "SELECT * FROM probe_t ORDER BY id";

#[test]
fn should_not_send_row_description_given_execute_without_describe() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", SELECT_ALL),
        support::bind_frame("p", "s", &[]),
        support::execute_frame("p"),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-no-describe", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D D C Z");
    assert_eq!(command_tags(&frames), vec!["SELECT 3"]);
}

#[test]
fn should_send_row_description_once_given_describe_portal_before_execute() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", SELECT_ALL),
        support::bind_frame("p", "s", &[]),
        support::describe_portal_frame("p"),
        support::execute_frame("p"),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-describe-portal", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 T D D D C Z");
}

#[test]
fn should_not_repeat_row_description_given_describe_statement_before_bind_and_execute() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", SELECT_ALL),
        support::describe_statement_frame("s"),
        support::bind_frame("p", "s", &[]),
        support::execute_frame("p"),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-describe-statement", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 t T 2 D D D C Z");
}

#[test]
fn should_not_send_row_description_given_limited_execute_without_describe() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", SELECT_ALL),
        support::bind_frame("p", "s", &[]),
        support::execute_limited_frame("p", 2),
        support::execute_limited_frame("p", 2),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-limited-no-describe", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D s D C Z");
}

#[test]
fn should_suspend_portal_given_page_ending_exactly_at_last_row() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", SELECT_ALL),
        support::bind_frame("p", "s", &[]),
        support::execute_limited_frame("p", 3),
        support::execute_limited_frame("p", 3),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-exact-boundary", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D D s C Z");
    assert_eq!(command_tags(&frames), vec!["SELECT 0"]);
}

#[test]
fn should_complete_portal_given_page_smaller_than_limit() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", SELECT_ALL),
        support::bind_frame("p", "s", &[]),
        support::execute_limited_frame("p", 4),
        support::execute_limited_frame("p", 4),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-short-page", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D D C C Z");
    assert_eq!(command_tags(&frames), vec!["SELECT 3", "SELECT 0"]);
}

#[test]
fn should_suspend_streaming_portal_given_page_ending_exactly_at_last_row() {
    // Arrange
    let batch = vec![
        support::parse_frame("s", "SELECT * FROM probe_t"),
        support::bind_frame("p", "s", &[]),
        support::execute_limited_frame("p", 3),
        support::execute_limited_frame("p", 3),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-streaming-boundary", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D D s C Z");
    assert_eq!(command_tags(&frames), vec!["SELECT 0"]);
}

#[test]
fn should_report_zero_row_tag_given_returning_portal_suspended_at_exact_boundary() {
    // Arrange
    let batch = vec![
        support::parse_frame(
            "s",
            "INSERT INTO probe_t (id, v) VALUES (10, 'x'), (11, 'y') RETURNING id",
        ),
        support::bind_frame("p", "s", &[]),
        support::execute_limited_frame("p", 2),
        support::execute_limited_frame("p", 2),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-returning-boundary", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D s C Z");
    assert_eq!(command_tags(&frames), vec!["INSERT 0 0"]);
}

#[test]
fn should_report_completion_given_returning_portal_page_smaller_than_limit() {
    // Arrange
    let batch = vec![
        support::parse_frame(
            "s",
            "INSERT INTO probe_t (id, v) VALUES (10, 'x'), (11, 'y') RETURNING id",
        ),
        support::bind_frame("p", "s", &[]),
        support::execute_limited_frame("p", 3),
        support::execute_limited_frame("p", 3),
        support::sync_frame(),
    ];

    // Act
    let frames = run_batch("portal-seq-returning-short", batch);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D C C Z");
    assert_eq!(command_tags(&frames), vec!["INSERT 0 2", "INSERT 0 0"]);
}

fn run_two_pages(label: &str, sql: &str) -> Frames {
    run_batch(
        label,
        vec![
            support::parse_frame("s", sql),
            support::bind_frame("p", "s", &[]),
            support::execute_limited_frame("p", 2),
            support::execute_limited_frame("p", 2),
            support::sync_frame(),
        ],
    )
}

#[test]
fn should_report_last_page_row_count_given_materialized_select_portal_resumed() {
    // Arrange
    let sql = SELECT_ALL;

    // Act
    let frames = run_two_pages("portal-seq-tag-select", sql);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D s D C Z");
    assert_eq!(command_tags(&frames), vec!["SELECT 1"]);
}

#[test]
fn should_report_last_page_row_count_given_streaming_select_portal_resumed() {
    // Arrange
    let sql = "SELECT * FROM probe_t";

    // Act
    let frames = run_two_pages("portal-seq-tag-streaming", sql);

    // Assert
    assert_eq!(kinds(&frames), "1 2 D D s D C Z");
    assert_eq!(command_tags(&frames), vec!["SELECT 1"]);
}

#[test]
fn should_report_last_page_row_count_given_returning_dml_portals_resumed() {
    // Arrange
    let cases = [
        (
            "INSERT INTO probe_t SELECT id + 10, v FROM probe_t RETURNING id",
            "INSERT 0 1",
        ),
        (
            "UPDATE probe_t SET v = 'z' WHERE id > 0 RETURNING id",
            "UPDATE 1",
        ),
        ("DELETE FROM probe_t WHERE id > 0 RETURNING id", "DELETE 1"),
    ];

    // Act
    let observed = cases.map(|(sql, _)| {
        let frames = run_two_pages("portal-seq-tag-dml", sql);
        (kinds(&frames), command_tags(&frames))
    });

    // Assert
    for ((_, expected), (sequence, tags)) in cases.iter().zip(observed) {
        assert_eq!(sequence, "1 2 D D s D C Z");
        assert_eq!(tags, vec![(*expected).to_string()]);
    }
}

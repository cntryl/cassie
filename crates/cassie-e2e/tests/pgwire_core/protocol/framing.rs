//! Frontend framing and message-level error contracts shared with PostgreSQL.
use super::support_pgwire as pgwire;

use std::time::Duration;

use pgwire::*;
use tokio::io::AsyncReadExt;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn raw_frame(tag: u8, length: i32, body: &[u8]) -> Vec<u8> {
    let mut frame = vec![tag];
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(body);
    frame
}

fn field(payload: &[u8], kind: char) -> Option<String> {
    parse_error_fields(payload)
        .into_iter()
        .find_map(|(field, value)| (field == kind).then_some(value))
}

/// Reads backend frames until the peer closes the connection.
async fn read_frames_until_closed(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Vec<(u8, Vec<u8>)> {
    let mut frames = Vec::new();
    loop {
        let mut tag = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(5), reader.read(&mut tag))
            .await
            .expect("connection should close instead of hanging");
        if !matches!(read, Ok(1)) {
            return frames;
        }
        let mut length = [0u8; 4];
        if reader.read_exact(&mut length).await.is_err() {
            return frames;
        }
        let size = usize::try_from(i32::from_be_bytes(length) - 4).expect("length");
        let mut payload = vec![0u8; size];
        if reader.read_exact(&mut payload).await.is_err() {
            return frames;
        }
        frames.push((tag[0], payload));
    }
}

fn assert_fatal_then_closed(frames: &[(u8, Vec<u8>)], message: Option<&str>) {
    assert_eq!(
        frames.len(),
        1,
        "only the FATAL error may precede the close"
    );
    assert_eq!(frames[0].0, b'E');
    assert_eq!(field(&frames[0].1, 'S').as_deref(), Some("FATAL"));
    assert_eq!(field(&frames[0].1, 'C').as_deref(), Some("08P01"));
    if let Some(message) = message {
        assert_eq!(field(&frames[0].1, 'M').as_deref(), Some(message));
    }
}

fn run_raw(bytes: Vec<Vec<u8>>) -> Vec<(u8, Vec<u8>)> {
    let runtime = runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let server = spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = socket.split();
        complete_startup(&mut reader, &mut writer).await;
        write_frames(&mut writer, bytes).await;
        let frames = read_frames_until_closed(&mut reader).await;
        server.stop().await;
        frames
    })
}

/// Writes each group as one client write and reads its answer through `ReadyForQuery`.
fn run_cycle_frames(cycles: Vec<Vec<Vec<u8>>>) -> Vec<Vec<(u8, Vec<u8>)>> {
    let runtime = runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let server = spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = socket.split();
        complete_startup(&mut reader, &mut writer).await;
        let mut answers = Vec::new();
        for cycle in cycles {
            write_frames(&mut writer, cycle).await;
            answers
                .push(read_frames_until_ready_within(&mut reader, Duration::from_secs(10)).await);
        }
        server.stop().await;
        answers
    })
}

fn run_cycle(frames: Vec<Vec<u8>>) -> Vec<(u8, Vec<u8>)> {
    let runtime = runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let server = spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = socket.split();
        complete_startup(&mut reader, &mut writer).await;
        write_frames(&mut writer, frames).await;
        let frames = read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
        server.stop().await;
        frames
    })
}

#[test]
fn should_close_with_fatal_error_when_bind_length_is_below_minimum() {
    // Arrange
    let frames = vec![
        raw_frame(b'B', 2, &[]),
        sync_frame(),
        simple_query_frame("SELECT 4242"),
    ];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_fatal_then_closed(&received, Some("invalid message length"));
}

#[test]
fn should_close_with_fatal_error_when_extended_frame_exceeds_maximum() {
    // Arrange
    let frames = vec![
        raw_frame(b'B', i32::MAX, &[]),
        sync_frame(),
        simple_query_frame("SELECT 4242"),
    ];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_fatal_then_closed(&received, Some("invalid message length"));
}

#[test]
fn should_close_with_fatal_error_when_simple_query_length_is_invalid() {
    // Arrange
    let frames = vec![raw_frame(b'Q', 2, &[]), simple_query_frame("SELECT 4242")];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_fatal_then_closed(&received, Some("invalid message length"));
}

#[test]
fn should_close_with_fatal_error_when_frame_length_is_invalid_while_awaiting_sync() {
    // Arrange
    let frames = vec![
        parse_frame("", "SELEC"),
        raw_frame(b'B', 2, &[]),
        sync_frame(),
        simple_query_frame("SELECT 4242"),
    ];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_eq!(received[0].0, b'E');
    assert_ne!(field(&received[0].1, 'S').as_deref(), Some("FATAL"));
    assert_fatal_then_closed(&received[1..], Some("invalid message length"));
}

#[test]
fn should_close_with_fatal_error_for_unknown_frontend_message_tag() {
    // Arrange
    let frames = vec![raw_frame(b'z', 4, &[]), simple_query_frame("SELECT 4242")];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_fatal_then_closed(&received, Some("invalid frontend message type 122"));
}

#[test]
fn should_fetch_all_rows_when_execute_row_limit_is_negative() {
    // Arrange
    let frames = vec![
        parse_frame("", "SELECT g FROM generate_series(1, 3) AS g"),
        bind_frame("", "", &[]),
        execute_limited_frame("", -1),
        sync_frame(),
    ];

    // Act
    let received = run_cycle(frames);

    // Assert
    assert_eq!(data_rows(&received).len(), 3);
    assert!(error_code(&received).is_none());
}

#[test]
fn should_reject_bind_to_existing_named_portal_with_duplicate_cursor_error() {
    // Arrange
    let frames = vec![
        parse_frame("s", "SELECT 1"),
        bind_frame("p1", "s", &[]),
        bind_frame("p1", "s", &[]),
        sync_frame(),
    ];

    // Act
    let received = run_cycle(frames);

    // Assert
    let tags = received.iter().map(|(tag, _)| *tag).collect::<Vec<_>>();
    assert_eq!(tags, vec![b'1', b'2', b'E', b'Z']);
    assert_eq!(error_code(&received).as_deref(), Some("42P03"));
    assert_eq!(
        field(&received[2].1, 'M').as_deref(),
        Some("cursor \"p1\" already exists")
    );
}

#[test]
fn should_allow_rebinding_named_portal_after_rejected_duplicate_bind_in_rolled_back_transaction() {
    // Arrange
    let runtime = runtime();
    let received = runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let server = spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = socket.split();
        complete_startup(&mut reader, &mut writer).await;
        write_frames(&mut writer, vec![simple_query_frame("BEGIN")]).await;
        let _ = read_frames_until_ready(&mut reader).await;
        write_frames(
            &mut writer,
            vec![
                parse_frame("s", "SELECT 7"),
                bind_frame("p1", "s", &[]),
                bind_frame("p1", "s", &[]),
                sync_frame(),
            ],
        )
        .await;
        let _ = read_frames_until_ready(&mut reader).await;
        write_frames(&mut writer, vec![simple_query_frame("ROLLBACK")]).await;
        let _ = read_frames_until_ready(&mut reader).await;

        // Act
        write_frames(
            &mut writer,
            vec![
                bind_frame("p1", "s", &[]),
                execute_frame("p1"),
                sync_frame(),
            ],
        )
        .await;
        let frames = read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
        server.stop().await;
        frames
    });

    // Assert
    assert!(error_code(&received).is_none());
    assert_eq!(data_rows(&received), vec![vec![Some("7".to_string())]]);
}

#[test]
fn should_replace_unnamed_portal_silently() {
    // Arrange
    let frames = vec![
        parse_frame("s", "SELECT 1"),
        bind_frame("", "s", &[]),
        bind_frame("", "s", &[]),
        sync_frame(),
    ];

    // Act
    let received = run_cycle(frames);

    // Assert
    let tags = received.iter().map(|(tag, _)| *tag).collect::<Vec<_>>();
    assert_eq!(tags, vec![b'1', b'2', b'2', b'Z']);
}

#[test]
fn should_report_duplicate_prepared_statement_with_sqlstate_42p05() {
    // Arrange
    let frames = vec![
        parse_frame("s1", "SELECT 1"),
        parse_frame("s1", "SELECT 2"),
        sync_frame(),
    ];

    // Act
    let received = run_cycle(frames);

    // Assert
    assert_eq!(error_code(&received).as_deref(), Some("42P05"));
    assert_eq!(
        field(&received[1].1, 'M').as_deref(),
        Some("prepared statement \"s1\" already exists")
    );
}

#[test]
fn should_report_invalid_utf8_simple_query_as_recoverable_22021() {
    // Arrange
    let mut query = b"SELECT '".to_vec();
    query.push(0xff);
    query.extend_from_slice(b"'\0");
    let frames = vec![
        raw_frame(b'Q', i32::try_from(query.len() + 4).expect("len"), &query),
        simple_query_frame("SELECT 4242"),
    ];
    let runtime = runtime();

    // Act
    let (first, second) = runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let server = spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = socket.split();
        complete_startup(&mut reader, &mut writer).await;
        write_frames(&mut writer, frames).await;
        let first = read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
        let second = read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
        server.stop().await;
        (first, second)
    });

    // Assert
    assert_eq!(error_code(&first).as_deref(), Some("22021"));
    assert_eq!(
        field(&first[0].1, 'M').as_deref(),
        Some("invalid byte sequence for encoding \"UTF8\": 0xff")
    );
    assert_eq!(data_rows(&second), vec![vec![Some("4242".to_string())]]);
}

#[test]
fn should_report_invalid_utf8_parse_text_as_recoverable_22021() {
    // Arrange
    let mut body = b"\0SELECT '".to_vec();
    body.push(0xff);
    body.extend_from_slice(b"'\0\0\0");
    let frames = vec![
        raw_frame(b'P', i32::try_from(body.len() + 4).expect("len"), &body),
        sync_frame(),
    ];

    // Act
    let received = run_cycle(frames);

    // Assert
    assert_eq!(error_code(&received).as_deref(), Some("22021"));
}

const OVER_CAP_BYTES: usize = 20 * 1024 * 1024;

fn over_cap_frame(tag: u8, filler: u8) -> Vec<u8> {
    let length = i32::try_from(OVER_CAP_BYTES + 4).expect("length");
    let mut frame = raw_frame(tag, length, &[]);
    frame.resize(frame.len() + OVER_CAP_BYTES, filler);
    frame
}

#[test]
fn should_stay_in_sync_after_discarding_oversized_simple_query_with_program_limit_error() {
    // Arrange
    let mut oversized = over_cap_frame(b'Q', b'x');
    // A valid C-string would end in NUL; the body is discarded without decoding.
    let last = oversized.len() - 1;
    oversized[last] = 0;

    // Act
    let received = run_cycle_frames(vec![
        vec![oversized],
        vec![simple_query_frame("SELECT 4242")],
    ]);

    // Assert
    assert_eq!(error_code(&received[0]).as_deref(), Some("54000"));
    assert_eq!(field(&received[0][0].1, 'S').as_deref(), Some("ERROR"));
    assert_eq!(
        data_rows(&received[1]),
        vec![vec![Some("4242".to_string())]]
    );
}

#[test]
fn should_discard_oversized_extended_message_until_sync_with_program_limit_error() {
    // Arrange
    let cycle = vec![
        over_cap_frame(b'P', 0),
        simple_query_frame("SELECT 1"),
        sync_frame(),
    ];

    // Act
    let received = run_cycle_frames(vec![cycle, vec![simple_query_frame("SELECT 4242")]]);

    // Assert
    let tags = received[0].iter().map(|(tag, _)| *tag).collect::<Vec<_>>();
    assert_eq!(tags, vec![b'E', b'Z']);
    assert_eq!(error_code(&received[0]).as_deref(), Some("54000"));
    assert_eq!(
        data_rows(&received[1]),
        vec![vec![Some("4242".to_string())]]
    );
}

#[test]
fn should_close_with_fatal_error_when_length_exceeds_postgresql_message_limit() {
    // Arrange
    let frames = vec![
        raw_frame(b'Q', 0x4000_0000, &[]),
        simple_query_frame("SELECT 4242"),
    ];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_fatal_then_closed(&received, Some("invalid message length"));
}

#[test]
fn should_close_with_fatal_error_for_password_message_tag_outside_authentication() {
    // Arrange
    let frames = vec![raw_frame(b'p', 4, &[]), simple_query_frame("SELECT 4242")];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_fatal_then_closed(&received, Some("invalid frontend message type 112"));
}

#[test]
fn should_close_with_fatal_error_for_password_message_tag_while_awaiting_sync() {
    // Arrange
    let frames = vec![
        parse_frame("", "SELEC"),
        raw_frame(b'p', 4, &[]),
        sync_frame(),
    ];

    // Act
    let received = run_raw(frames);

    // Assert
    assert_eq!(received[0].0, b'E');
    assert_fatal_then_closed(&received[1..], Some("invalid frontend message type 112"));
}

//! Protocol 3.0 through 3.2 startup and cancel-key behavior, compared with
//! PostgreSQL 18.6 observations (`NegotiateProtocolVersion`, `BackendKeyData`
//! secret length and `CancelRequest` length rules).

use std::time::Duration;

use cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::startup_negotiation::Served;
use crate::startup_negotiation::{field, read_frame, runtime, startup_with};
use crate::support_pgwire as wire;

const CANCEL_REQUEST_CODE: i32 = 80_877_102;
const READ_LIMIT: Duration = Duration::from_secs(5);

/// Starts a session with the given protocol code and returns its socket, the
/// frames received before authentication, and the backend process id and key.
async fn start_session(
    served: &Served,
    code: i32,
    extra: &[(&str, &str)],
) -> (tokio::net::TcpStream, Vec<u8>, i32, Vec<u8>) {
    let mut socket = served.connect().await;
    socket
        .write_all(&startup_with(code, extra))
        .await
        .expect("write startup");
    let (first_tag, first_payload) = {
        let (tag, payload) = read_frame(&mut socket).await;
        if tag == b'v' {
            let mut negotiated = vec![tag];
            negotiated.extend_from_slice(&payload);
            (tag, negotiated)
        } else {
            let frames = finish_after_challenge(&mut socket, (tag, payload)).await;
            return finish_session(socket, &frames, Vec::new());
        }
    };
    assert_eq!(first_tag, b'v');
    let challenge = read_frame(&mut socket).await;
    let frames = finish_after_challenge(&mut socket, challenge).await;
    finish_session(socket, &frames, first_payload)
}

async fn finish_after_challenge(
    socket: &mut tokio::net::TcpStream,
    challenge: (u8, Vec<u8>),
) -> Vec<(u8, Vec<u8>)> {
    assert_eq!(challenge.0, b'R');
    socket
        .write_all(&wire::password_message(
            crate::support_sql::test_root_password(),
        ))
        .await
        .expect("write password");
    wire::read_frames_until_ready_within(socket, READ_LIMIT).await
}

fn finish_session(
    socket: tokio::net::TcpStream,
    frames: &[(u8, Vec<u8>)],
    negotiation: Vec<u8>,
) -> (tokio::net::TcpStream, Vec<u8>, i32, Vec<u8>) {
    let key_data = frames
        .iter()
        .find(|frame| frame.0 == b'K')
        .expect("BackendKeyData before ReadyForQuery");
    let process_id = i32::from_be_bytes(key_data.1[..4].try_into().expect("process id"));
    (socket, negotiation, process_id, key_data.1[4..].to_vec())
}

fn cancel_frame(process_id: i32, key: &[u8], declared_length: Option<usize>) -> Vec<u8> {
    let length = declared_length.unwrap_or(12 + key.len());
    let mut frame = i32::try_from(length)
        .expect("declared length")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&CANCEL_REQUEST_CODE.to_be_bytes());
    frame.extend_from_slice(&process_id.to_be_bytes());
    frame.extend_from_slice(key);
    frame
}

async fn send_cancel(served: &Served, frame: &[u8]) {
    let mut socket = served.connect().await;
    socket.write_all(frame).await.expect("write CancelRequest");
    socket
        .shutdown()
        .await
        .expect("close CancelRequest write side");
    let mut response = [0_u8; 1];
    let received = tokio::time::timeout(READ_LIMIT, socket.read(&mut response))
        .await
        .expect("CancelRequest handled")
        .expect("read CancelRequest close");
    assert_eq!(received, 0, "CancelRequest has no response body");
}

/// Runs a sleeping query, delivers `cancel` while it is paused at the sleep
/// boundary, resumes it, and returns the query's frames.
async fn run_sleep_with_cancel(
    served: &Served,
    socket: &mut tokio::net::TcpStream,
    cancel: &[u8],
) -> Vec<(u8, Vec<u8>)> {
    let (_guard, selected, resume) = pause_next_query_at_sleep_entry();
    socket
        .write_all(&wire::simple_query_frame("SELECT pg_sleep(0.2)"))
        .await
        .expect("write sleeping query");
    tokio::task::spawn_blocking(move || selected.recv_timeout(READ_LIMIT))
        .await
        .expect("sleep-entry observer task")
        .expect("query must reach the controlled sleep boundary");
    send_cancel(served, cancel).await;
    resume.send(()).expect("resume the paused statement");
    wire::read_frames_until_ready_within(socket, READ_LIMIT).await
}

fn random_wrong_key(length: usize) -> Vec<u8> {
    let mut key = Vec::new();
    while key.len() < length {
        key.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    key.truncate(length);
    key
}

#[test]
fn should_skip_negotiation_given_protocol_3_2_without_options() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, negotiation, _, _) = start_session(&served, 0x0003_0002, &[]).await;

        // Assert
        assert!(
            negotiation.is_empty(),
            "3.2 must not get NegotiateProtocolVersion"
        );
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_skip_negotiation_given_protocol_3_1_without_options() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, negotiation, _, _) = start_session(&served, 0x0003_0001, &[]).await;

        // Assert
        assert!(
            negotiation.is_empty(),
            "3.1 must not get NegotiateProtocolVersion"
        );
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_issue_a_32_byte_secret_key_given_protocol_3_2() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, _, _, key) = start_session(&served, 0x0003_0002, &[]).await;

        // Assert
        assert_eq!(key.len(), 32);
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_issue_a_4_byte_secret_key_given_protocol_3_1() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, _, _, key) = start_session(&served, 0x0003_0001, &[]).await;

        // Assert
        assert_eq!(key.len(), 4);
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_issue_a_4_byte_secret_key_given_protocol_3_0() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, _, _, key) = start_session(&served, 0x0003_0000, &[]).await;

        // Assert
        assert_eq!(key.len(), 4);
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_issue_distinct_secret_keys_given_two_protocol_3_2_sessions() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (first_socket, _, _, first_key) = start_session(&served, 0x0003_0002, &[]).await;

        // Act
        let (second_socket, _, _, second_key) = start_session(&served, 0x0003_0002, &[]).await;

        // Assert
        assert_ne!(first_key, second_key);
        drop((first_socket, second_socket));
        served.stop().await;
    });
}

#[test]
fn should_negotiate_down_to_3_2_given_protocol_3_3() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, negotiation, _, key) = start_session(&served, 0x0003_0003, &[]).await;

        // Assert
        let mut expected = vec![b'v'];
        expected.extend_from_slice(&0x0003_0002_i32.to_be_bytes());
        expected.extend_from_slice(&0_i32.to_be_bytes());
        assert_eq!(negotiation, expected);
        assert_eq!(key.len(), 32, "a 3.3 client continues as 3.2");
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_list_options_with_protocol_3_2_given_options_on_a_3_2_startup() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, negotiation, _, key) =
            start_session(&served, 0x0003_0002, &[("_pq_.foo", "1")]).await;

        // Assert
        let mut expected = vec![b'v'];
        expected.extend_from_slice(&0x0003_0002_i32.to_be_bytes());
        expected.extend_from_slice(&1_i32.to_be_bytes());
        expected.extend_from_slice(b"_pq_.foo\0");
        assert_eq!(negotiation, expected);
        assert_eq!(key.len(), 32);
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_keep_protocol_3_1_given_options_on_a_3_1_startup() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;

        // Act
        let (socket, negotiation, _, key) =
            start_session(&served, 0x0003_0001, &[("_pq_.foo", "1")]).await;

        // Assert
        let mut expected = vec![b'v'];
        expected.extend_from_slice(&0x0003_0001_i32.to_be_bytes());
        expected.extend_from_slice(&1_i32.to_be_bytes());
        expected.extend_from_slice(b"_pq_.foo\0");
        assert_eq!(negotiation, expected);
        assert_eq!(key.len(), 4);
        drop(socket);
        served.stop().await;
    });
}

#[test]
fn should_name_protocol_3_2_given_an_unsupported_major_version() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;

        // Act
        socket
            .write_all(&startup_with(0x0004_0000, &[]))
            .await
            .expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("unsupported frontend protocol 4.0: server supports 3.0 to 3.2")
        );
        served.stop().await;
    });
}

#[test]
fn should_cancel_the_query_given_the_full_32_byte_key() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, key) = start_session(&served, 0x0003_0002, &[]).await;
        let cancel = cancel_frame(process_id, &key, None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames).as_deref(), Some("57014"));
        served.stop().await;
    });
}

#[test]
fn should_cancel_the_query_given_the_full_4_byte_key_on_protocol_3_1() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, key) = start_session(&served, 0x0003_0001, &[]).await;
        let cancel = cancel_frame(process_id, &key, None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames).as_deref(), Some("57014"));
        served.stop().await;
    });
}

#[test]
fn should_not_cancel_the_query_given_a_4_byte_prefix_of_a_32_byte_key() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, key) = start_session(&served, 0x0003_0002, &[]).await;
        let cancel = cancel_frame(process_id, &key[..4], None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        served.stop().await;
    });
}

#[test]
fn should_not_cancel_the_query_given_a_16_byte_prefix_of_a_32_byte_key() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, key) = start_session(&served, 0x0003_0002, &[]).await;
        let cancel = cancel_frame(process_id, &key[..16], None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        served.stop().await;
    });
}

#[test]
fn should_not_cancel_the_query_given_a_wrong_key_of_the_right_length() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, _) = start_session(&served, 0x0003_0002, &[]).await;
        let cancel = cancel_frame(process_id, &random_wrong_key(32), None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        served.stop().await;
    });
}

#[test]
fn should_not_cancel_the_query_given_a_longer_request_that_starts_with_a_4_byte_key() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, key) = start_session(&served, 0x0003_0000, &[]).await;
        let mut padded = key.clone();
        padded.extend_from_slice(&[0_u8; 28]);
        let cancel = cancel_frame(process_id, &padded, None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        served.stop().await;
    });
}

#[test]
fn should_not_cancel_the_query_given_a_request_longer_than_the_maximum_key() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let (mut socket, _, process_id, key) = start_session(&served, 0x0003_0002, &[]).await;
        let mut padded = key.clone();
        padded.resize(257, 0);
        let cancel = cancel_frame(process_id, &padded, None);

        // Act
        let frames = run_sleep_with_cancel(&served, &mut socket, &cancel).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        served.stop().await;
    });
}

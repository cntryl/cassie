//! Startup negotiation: protocol version, encryption requests, identity, and
//! authentication failures, compared with PostgreSQL 18.6 observations.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::support_pgwire as wire;

const SSL_REQUEST: i32 = 80_877_103;
const GSSENC_REQUEST: i32 = 80_877_104;

pub(crate) struct Served {
    pub(crate) address: SocketAddr,
    shutdown: Arc<cassie::shutdown::Shutdown>,
    server: tokio::task::JoinHandle<Result<(), cassie_runtime::CassieError>>,
}

impl Served {
    pub(crate) async fn start() -> Self {
        let config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            ..CassieRuntimeConfig::default()
        };
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("Cassie"));
        cassie.startup().expect("startup");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            cassie,
            config,
            Arc::clone(&shutdown),
        ));
        Self {
            address,
            shutdown,
            server,
        }
    }

    pub(crate) async fn connect(&self) -> tokio::net::TcpStream {
        tokio::net::TcpStream::connect(self.address)
            .await
            .expect("connect")
    }

    pub(crate) async fn stop(self) {
        self.shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), self.server)
            .await
            .expect("shutdown completes")
            .expect("server task")
            .expect("graceful server shutdown");
    }
}

pub(crate) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
}

fn packet(code: i32, params: &[(&str, &str)]) -> Vec<u8> {
    let mut payload = code.to_be_bytes().to_vec();
    for (key, value) in params {
        payload.extend_from_slice(key.as_bytes());
        payload.push(0);
        payload.extend_from_slice(value.as_bytes());
        payload.push(0);
    }
    payload.push(0);
    let mut frame = i32::try_from(payload.len() + 4)
        .expect("startup length")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&payload);
    frame
}

pub(crate) fn startup_with(code: i32, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut params = vec![("user", "root"), ("database", "postgres")];
    params.extend_from_slice(extra);
    packet(code, &params)
}

fn request_frame(code: i32) -> Vec<u8> {
    let mut frame = 8_i32.to_be_bytes().to_vec();
    frame.extend_from_slice(&code.to_be_bytes());
    frame
}

pub(crate) fn field(payload: &[u8], code: char) -> Option<String> {
    wire::parse_error_fields(payload)
        .into_iter()
        .find(|(kind, _)| *kind == code)
        .map(|(_, value)| value)
}

async fn read_byte(socket: &mut tokio::net::TcpStream) -> u8 {
    let mut byte = [0_u8; 1];
    tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut byte))
        .await
        .expect("answer arrives")
        .expect("read answer");
    byte[0]
}

pub(crate) async fn read_frame(socket: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(5), wire::read_wire_frame(socket))
        .await
        .expect("frame arrives")
}

pub(crate) async fn finish_with_password(socket: &mut tokio::net::TcpStream) -> Vec<(u8, Vec<u8>)> {
    let challenge = read_frame(socket).await;
    assert_eq!(challenge.0, b'R');
    socket
        .write_all(&wire::password_message(
            crate::support_sql::test_root_password(),
        ))
        .await
        .expect("write password");
    wire::read_frames_until_ready_within(socket, Duration::from_secs(5)).await
}

#[test]
fn should_reject_startup_given_no_user_parameter() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        let startup = packet(0x0003_0000, &[("database", "postgres")]);

        // Act
        socket.write_all(&startup).await.expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'S').as_deref(), Some("FATAL"));
        assert_eq!(field(&payload, 'C').as_deref(), Some("28000"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("no PostgreSQL user name specified in startup packet")
        );
        served.stop().await;
    });
}

#[test]
fn should_reject_startup_given_an_empty_user_parameter() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        let startup = packet(0x0003_0000, &[("user", ""), ("database", "postgres")]);

        // Act
        socket.write_all(&startup).await.expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'C').as_deref(), Some("28000"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("no PostgreSQL user name specified in startup packet")
        );
        served.stop().await;
    });
}

#[test]
fn should_name_the_root_user_given_a_wrong_password() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let wrong_password = uuid::Uuid::new_v4().to_string();
        let mut socket = served.connect().await;
        socket
            .write_all(&startup_with(0x0003_0000, &[]))
            .await
            .expect("write startup");
        assert_eq!(read_frame(&mut socket).await.0, b'R');

        // Act
        socket
            .write_all(&wire::password_message(&wrong_password))
            .await
            .expect("write password");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'S').as_deref(), Some("FATAL"));
        assert_eq!(field(&payload, 'C').as_deref(), Some("28P01"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("password authentication failed for user \"root\"")
        );
        served.stop().await;
    });
}

#[test]
fn should_name_the_requested_user_given_an_unknown_user() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&packet(
                0x0003_0000,
                &[("user", "bob"), ("database", "postgres")],
            ))
            .await
            .expect("write startup");
        assert_eq!(read_frame(&mut socket).await.0, b'R');

        // Act
        socket
            .write_all(&wire::password_message(
                crate::support_sql::test_root_password(),
            ))
            .await
            .expect("write password");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'C').as_deref(), Some("28P01"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("password authentication failed for user \"bob\"")
        );
        served.stop().await;
    });
}

#[test]
fn should_negotiate_protocol_version_given_a_newer_minor_version() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;

        // Act
        socket
            .write_all(&startup_with(0x0003_0003, &[]))
            .await
            .expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'v');
        let mut expected = 0x0003_0002_i32.to_be_bytes().to_vec();
        expected.extend_from_slice(&0_i32.to_be_bytes());
        assert_eq!(payload, expected, "newest protocol 3.2 and no option names");
        served.stop().await;
    });
}

#[test]
fn should_complete_the_handshake_given_a_negotiated_minor_version() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&startup_with(0x0003_0003, &[]))
            .await
            .expect("write startup");
        assert_eq!(read_frame(&mut socket).await.0, b'v');

        // Act
        let frames = finish_with_password(&mut socket).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        assert_eq!(frames.last().map(|frame| frame.0), Some(b'Z'));
        served.stop().await;
    });
}

#[test]
fn should_list_protocol_options_given_unrecognized_pq_startup_parameters() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        let startup = startup_with(0x0003_0000, &[("_pq_.foo", "1"), ("_pq_.bar", "2")]);

        // Act
        socket.write_all(&startup).await.expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'v');
        let mut expected = 0x0003_0000_i32.to_be_bytes().to_vec();
        expected.extend_from_slice(&2_i32.to_be_bytes());
        expected.extend_from_slice(b"_pq_.foo\0_pq_.bar\0");
        assert_eq!(payload, expected);
        served.stop().await;
    });
}

#[test]
fn should_reject_startup_given_an_unsupported_major_protocol() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;

        // Act
        socket
            .write_all(&startup_with(0x0002_0000, &[]))
            .await
            .expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'C').as_deref(), Some("0A000"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("unsupported frontend protocol 2.0: server supports 3.0 to 3.2")
        );
        served.stop().await;
    });
}

#[test]
fn should_answer_n_given_a_gssenc_request() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;

        // Act
        socket
            .write_all(&request_frame(GSSENC_REQUEST))
            .await
            .expect("write GSSENCRequest");
        let answer = read_byte(&mut socket).await;

        // Assert
        assert_eq!(answer, b'N');
        served.stop().await;
    });
}

#[test]
fn should_complete_startup_given_a_declined_gssenc_request() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&request_frame(GSSENC_REQUEST))
            .await
            .expect("write GSSENCRequest");
        assert_eq!(read_byte(&mut socket).await, b'N');

        // Act
        socket
            .write_all(&startup_with(0x0003_0000, &[]))
            .await
            .expect("write startup");
        let frames = finish_with_password(&mut socket).await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        assert_eq!(frames.last().map(|frame| frame.0), Some(b'Z'));
        served.stop().await;
    });
}

#[test]
fn should_decline_both_requests_given_gssenc_then_ssl() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&request_frame(GSSENC_REQUEST))
            .await
            .expect("write GSSENCRequest");
        assert_eq!(read_byte(&mut socket).await, b'N');

        // Act
        socket
            .write_all(&request_frame(SSL_REQUEST))
            .await
            .expect("write SSLRequest");
        let answer = read_byte(&mut socket).await;

        // Assert
        assert_eq!(answer, b'N');
        served.stop().await;
    });
}

#[test]
fn should_reject_a_second_ssl_request_given_a_declined_first_request() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&request_frame(SSL_REQUEST))
            .await
            .expect("write first SSLRequest");
        assert_eq!(read_byte(&mut socket).await, b'N');

        // Act
        socket
            .write_all(&request_frame(SSL_REQUEST))
            .await
            .expect("write second SSLRequest");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'C').as_deref(), Some("0A000"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("unsupported frontend protocol 1234.5679: server supports 3.0 to 3.2")
        );
        served.stop().await;
    });
}

#[test]
fn should_complete_startup_given_replication_false_in_any_boolean_spelling() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut outcomes = Vec::new();

        // Act
        for spelling in ["false", "OFF", "No", "0"] {
            let mut socket = served.connect().await;
            socket
                .write_all(&startup_with(0x0003_0000, &[("replication", spelling)]))
                .await
                .expect("write startup");
            let frames = finish_with_password(&mut socket).await;
            outcomes.push((
                wire::error_code(&frames),
                frames.last().map(|frame| frame.0),
            ));
        }

        // Assert
        assert!(outcomes
            .iter()
            .all(|outcome| *outcome == (None, Some(b'Z'))));
        served.stop().await;
    });
}

#[test]
fn should_deny_wal_sender_after_authentication_given_replication_requested() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&startup_with(0x0003_0000, &[("replication", "database")]))
            .await
            .expect("write startup");
        assert_eq!(read_frame(&mut socket).await.0, b'R');
        socket
            .write_all(&wire::password_message(
                crate::support_sql::test_root_password(),
            ))
            .await
            .expect("write password");
        assert_eq!(read_frame(&mut socket).await.0, b'R');

        // Act
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'S').as_deref(), Some("FATAL"));
        assert_eq!(field(&payload, 'C').as_deref(), Some("42501"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("permission denied to start WAL sender")
        );
        served.stop().await;
    });
}

#[test]
fn should_reject_startup_given_an_invalid_replication_value() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;

        // Act
        socket
            .write_all(&startup_with(0x0003_0000, &[("replication", "junk")]))
            .await
            .expect("write startup");
        let (tag, payload) = read_frame(&mut socket).await;

        // Assert
        assert_eq!(tag, b'E');
        assert_eq!(field(&payload, 'C').as_deref(), Some("22023"));
        assert_eq!(
            field(&payload, 'M').as_deref(),
            Some("invalid value for parameter \"replication\": \"junk\"")
        );
        served.stop().await;
    });
}

#[test]
fn should_close_silently_given_a_startup_length_below_eight() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        let mut frame = 7_i32.to_be_bytes().to_vec();
        frame.extend_from_slice(&[0, 3, 0]);

        // Act
        socket.write_all(&frame).await.expect("write short startup");
        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut received))
            .await
            .expect("connection closes")
            .expect("read until close");

        // Assert
        assert!(received.is_empty(), "no ErrorResponse before close");
        served.stop().await;
    });
}

#[test]
fn should_close_silently_when_only_a_short_startup_length_is_sent() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;

        // Act
        socket
            .write_all(&7_i32.to_be_bytes())
            .await
            .expect("write short length");
        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut received))
            .await
            .expect("connection closes without waiting for trailing bytes")
            .expect("read until close");

        // Assert
        assert!(received.is_empty(), "no ErrorResponse before close");
        served.stop().await;
    });
}

#[test]
fn should_report_identity_parameters_given_a_completed_startup() {
    // Arrange
    runtime().block_on(async {
        let served = Served::start().await;
        let mut socket = served.connect().await;
        socket
            .write_all(&startup_with(0x0003_0000, &[]))
            .await
            .expect("write startup");

        // Act
        let frames = finish_with_password(&mut socket).await;

        // Assert
        let statuses = frames
            .iter()
            .filter(|(tag, _)| *tag == b'S')
            .map(|(_, payload)| {
                let mut parts = payload.split(|byte| *byte == 0);
                let name = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
                let value = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
                (name, value)
            })
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(statuses.get("is_superuser").map(String::as_str), Some("on"));
        assert_eq!(
            statuses.get("session_authorization").map(String::as_str),
            Some("root")
        );
        assert_eq!(
            statuses.get("in_hot_standby").map(String::as_str),
            Some("off")
        );
        served.stop().await;
    });
}

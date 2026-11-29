//! Server-enforced `idle_in_transaction_session_timeout` and `idle_session_timeout`.

use std::time::Duration;

use tokio::io::AsyncReadExt;

use super::support_pgwire as wire;

const HANG_GUARD: Duration = Duration::from_secs(20);

fn current_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

async fn run(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    sql: &str,
) -> Vec<(u8, Vec<u8>)> {
    wire::write_frames(writer, vec![wire::simple_query_frame(sql)]).await;
    wire::read_frames_until_ready_within(reader, HANG_GUARD).await
}

/// Reads the next frame, which must be a FATAL `ErrorResponse`, then asserts EOF.
async fn expect_fatal_then_close(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    sqlstate: &str,
    message: &str,
) {
    let frame = tokio::time::timeout(HANG_GUARD, wire::read_wire_frame(reader))
        .await
        .expect("server should terminate the idle session");
    assert_eq!(frame.0, b'E', "expected ErrorResponse");
    let fields = wire::parse_error_fields(&frame.1);
    let field = |kind: char| {
        fields
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(field('S'), Some("FATAL"));
    assert_eq!(field('C'), Some(sqlstate));
    assert_eq!(field('M'), Some(message));
    let mut rest = Vec::new();
    tokio::time::timeout(HANG_GUARD, reader.read_to_end(&mut rest))
        .await
        .expect("connection should close after the FATAL error")
        .ok();
    assert!(rest.is_empty(), "no frames expected after FATAL");
}

#[test]
fn should_roll_back_transaction_when_idle_in_transaction_session_terminated() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let setup = cassie.create_session("tester", None);
        cassie
            .execute_sql(&setup, "CREATE TABLE idle_tx (id INT PRIMARY KEY)", vec![])
            .expect("create table");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        run(
            &mut writer,
            &mut reader,
            "SET idle_in_transaction_session_timeout = 50",
        )
        .await;
        run(&mut writer, &mut reader, "BEGIN").await;
        run(&mut writer, &mut reader, "INSERT INTO idle_tx VALUES (1)").await;

        // Act
        // The server's own timer fires; the client just waits.

        // Assert
        expect_fatal_then_close(
            &mut reader,
            "25P03",
            "terminating connection due to idle-in-transaction timeout",
        )
        .await;
        let observer = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect observer");
        let (mut observer_reader, mut observer_writer) = tokio::io::split(observer);
        wire::complete_startup(&mut observer_reader, &mut observer_writer).await;
        let rows = run(
            &mut observer_writer,
            &mut observer_reader,
            "SELECT count(*) FROM idle_tx",
        )
        .await;
        assert_eq!(wire::data_rows(&rows), vec![vec![Some("0".to_owned())]]);
        server.stop().await;
    });
}

#[test]
fn should_terminate_idle_aborted_transaction_session() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        run(
            &mut writer,
            &mut reader,
            "SET idle_in_transaction_session_timeout = 50",
        )
        .await;
        run(&mut writer, &mut reader, "BEGIN").await;
        let failed = run(&mut writer, &mut reader, "SELECT * FROM missing_idle_table").await;
        assert_eq!(failed.last().expect("ready").1, vec![b'E']);

        // Act
        // The server timer fires; the client just waits.

        // Assert
        expect_fatal_then_close(
            &mut reader,
            "25P03",
            "terminating connection due to idle-in-transaction timeout",
        )
        .await;
        server.stop().await;
    });
}

#[test]
fn should_terminate_idle_session_outside_transaction() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        run(&mut writer, &mut reader, "SET idle_session_timeout = 50").await;

        // Act
        // The server timer fires; the client just waits.

        // Assert
        expect_fatal_then_close(
            &mut reader,
            "57P05",
            "terminating connection due to idle-session timeout",
        )
        .await;
        server.stop().await;
    });
}

#[test]
fn should_not_apply_idle_session_timeout_inside_transaction() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        run(&mut writer, &mut reader, "SET idle_session_timeout = 50").await;
        run(
            &mut writer,
            &mut reader,
            "SET idle_in_transaction_session_timeout = 400",
        )
        .await;
        run(&mut writer, &mut reader, "BEGIN").await;

        // Act
        // The 50 ms idle-session limit must not apply inside a transaction.

        // Assert
        expect_fatal_then_close(
            &mut reader,
            "25P03",
            "terminating connection due to idle-in-transaction timeout",
        )
        .await;
        server.stop().await;
    });
}

#[test]
fn should_keep_session_open_when_idle_timeouts_are_zero() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        run(&mut writer, &mut reader, "SET idle_session_timeout = 0").await;
        run(
            &mut writer,
            &mut reader,
            "SET idle_in_transaction_session_timeout = 0",
        )
        .await;
        run(&mut writer, &mut reader, "BEGIN").await;

        // Act
        let mut byte = [0u8; 1];
        let pending =
            tokio::time::timeout(Duration::from_millis(300), reader.read(&mut byte)).await;
        let frames = run(&mut writer, &mut reader, "SELECT 1").await;

        // Assert
        assert!(pending.is_err(), "no server message expected while idle");
        assert_eq!(wire::data_rows(&frames), vec![vec![Some("1".to_owned())]]);
        server.stop().await;
    });
}

#[test]
fn should_not_terminate_session_while_query_is_running() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        run(&mut writer, &mut reader, "SET idle_session_timeout = 100").await;

        // Act
        let frames = run(&mut writer, &mut reader, "SELECT pg_sleep(0.4)").await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        assert_eq!(frames.last().expect("ready").1, vec![b'I']);
        server.stop().await;
    });
}

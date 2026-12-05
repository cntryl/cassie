//! Scalar window partition cancellation and refusal through one pgwire session.

use super::{assert_window_rows, wire};
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedReadHalf;

type Frames = Vec<(u8, Vec<u8>)>;

fn query(width: usize) -> String {
    // The first four members have been buffered when the fifth partition key
    // reaches pg_sleep. A zero duration supplies a test pause without sleeping.
    format!(
        "SELECT n::INT4 AS n, row_number() OVER (
             PARTITION BY CASE WHEN n = 5 THEN
                 CASE WHEN pg_sleep(0) IS NOT NULL THEN repeat('g', {width}) ELSE 'unused' END
                 ELSE 'g' END
             ORDER BY n
         ) AS rn
         FROM generate_series(1, 5) AS source(n) ORDER BY n"
    )
}

#[test]
fn should_recover_the_same_wire_session_after_scalar_window_cancellation_and_refusal() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.query_memory_budget_bytes = 64 * 1024;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(64 * 1024);
    config.limits.query_timeout_ms = 0;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");

    // Act
    let (baseline, canceled, refused, recovery) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(run_case(cassie));

    // Assert
    let rows = (1..=5)
        .map(|n| vec![Some(n.to_string()), Some(n.to_string())])
        .collect::<Vec<_>>();
    assert_window_rows(&baseline, &[23, 20], &rows);
    for (frames, code) in [(&canceled, "57014"), (&refused, "54000")] {
        assert_eq!(
            wire::error_code(frames).as_deref(),
            Some(code),
            "unsuccessful scalar window: {frames:?}",
        );
        assert!(!frames
            .iter()
            .any(|(tag, _)| matches!(tag, b'T' | b'D' | b'C')));
        assert_eq!(frames.last(), Some(&(b'Z', vec![b'I'])));
    }
    assert_window_rows(&recovery, &[23, 20], &rows);
}

async fn run_case(cassie: Cassie) -> (Frames, Frames, Frames, Frames) {
    let observer = cassie.clone();
    let server = wire::spawn_server(cassie).await;
    let socket = tokio::net::TcpStream::connect(server.addr)
        .await
        .expect("connect");
    let (mut reader, mut writer) = socket.into_split();
    let (pid, secret) = wire::complete_startup_with_backend_key(&mut reader, &mut writer).await;
    wire::write_frames(&mut writer, vec![wire::simple_query_frame(&query(1))]).await;
    let baseline = response(&mut reader).await;

    let canceled = {
        let (_pause, selected, resume) = cassie::runtime::pause_next_query_at_sleep_entry();
        wire::write_frames(&mut writer, vec![wire::simple_query_frame(&query(1))]).await;
        wait_for_partition_key(selected).await;
        assert!(
            observer
                .runtime()
                .snapshot()
                .query
                .shared_current_accounted_memory_bytes
                > 0
        );
        cancel(server.addr, pid, secret).await;
        resume.send(()).expect("resume after cancellation");
        response(&mut reader).await
    };
    assert_eq!(
        observer
            .runtime()
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
        0
    );

    let refused = {
        let (_pause, selected, resume) = cassie::runtime::pause_next_query_at_sleep_entry();
        wire::write_frames(
            &mut writer,
            vec![wire::simple_query_frame(&query(64 * 1024))],
        )
        .await;
        wait_for_partition_key(selected).await;
        resume.send(()).expect("resume the wide partition key");
        response(&mut reader).await
    };
    assert_eq!(
        observer
            .runtime()
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
        0
    );

    wire::write_frames(&mut writer, vec![wire::simple_query_frame(&query(1))]).await;
    let recovery = response(&mut reader).await;
    drop((reader, writer));
    server.stop().await;
    (baseline, canceled, refused, recovery)
}

async fn response(reader: &mut OwnedReadHalf) -> Frames {
    wire::read_frames_until_ready_within(reader, Duration::from_secs(5)).await
}

async fn wait_for_partition_key(selected: std::sync::mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || selected.recv_timeout(Duration::from_secs(5)))
        .await
        .expect("partition key observer")
        .expect("scalar window reached its fifth partition key");
}

async fn cancel(address: SocketAddr, pid: i32, secret: i32) {
    let mut socket = tokio::net::TcpStream::connect(address)
        .await
        .expect("cancel connection");
    socket
        .write_all(&wire::cancel_request_frame(pid, secret))
        .await
        .expect("CancelRequest");
    socket.shutdown().await.expect("finished CancelRequest");
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), socket.read(&mut byte))
            .await
            .expect("CancelRequest must finish")
            .expect("read cancel connection"),
        0
    );
}

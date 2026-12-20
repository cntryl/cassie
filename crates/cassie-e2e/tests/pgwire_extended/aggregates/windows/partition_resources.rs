//! Scalar window partition cancellation and refusal through one pgwire session.

use super::{assert_window_rows, wire};
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

type Frames = Vec<(u8, Vec<u8>)>;

const SHARED_BUDGET: usize = 512 * 1024;
const REFUSAL_HEADROOM: usize = 24 * 1024;
const LATE_KEY_BYTES: usize = 16 * 1024;
const EARLIER_KEYS: usize = 8;
const WIDE_EARLIER_KEY_BYTES: usize = 4 * 1024;
const LATE_KEY_ROW: usize = EARLIER_KEYS + 1;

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

fn distinct_keys_query(earlier_key_bytes: usize) -> String {
    format!(
        "SELECT n::INT4 AS n, row_number() OVER (
             PARTITION BY CASE WHEN n = {LATE_KEY_ROW} THEN
                 CASE WHEN pg_sleep(0) IS NOT NULL THEN repeat('g', {LATE_KEY_BYTES}) ELSE 'unused' END
                 ELSE repeat(n::TEXT, {earlier_key_bytes:<5}) END
             ORDER BY n
         ) AS rn
         FROM generate_series(1, {LATE_KEY_ROW}) AS source(n) ORDER BY n"
    )
}

#[test]
fn should_recover_the_same_wire_session_given_scalar_window_cancellation_and_refusal() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.query_memory_budget_bytes = 1024 * 1024;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(SHARED_BUDGET);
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
        let (_pause, selected, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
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

    let refused = refuse_with_retained_partitions(&mut reader, &mut writer, &observer).await;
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

async fn refuse_with_retained_partitions(
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    observer: &Cassie,
) -> Frames {
    let (fitting, narrow_retained) = run_distinct_keys(reader, writer, observer, 1, None).await;
    let rows = (1..=LATE_KEY_ROW)
        .map(|n| vec![Some(n.to_string()), Some("1".to_owned())])
        .collect::<Vec<_>>();
    assert_window_rows(&fitting, &[23, 20], &rows);
    // Both queries reach the same late REPEAT under the same limits. The
    // second query has already retained wider keys by this point, so charge
    // the competing request only after the earlier conversions complete.
    let (refused, wide_retained) = run_distinct_keys(
        reader,
        writer,
        observer,
        WIDE_EARLIER_KEY_BYTES,
        Some(REFUSAL_HEADROOM),
    )
    .await;
    let added_key_bytes = EARLIER_KEYS * (WIDE_EARLIER_KEY_BYTES - 1);
    assert!(
        wide_retained >= narrow_retained + added_key_bytes,
        "{narrow_retained} bytes for narrow keys, {wide_retained} for wide keys"
    );
    refused
}

async fn run_distinct_keys(
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    observer: &Cassie,
    earlier_key_bytes: usize,
    headroom: Option<usize>,
) -> (Frames, usize) {
    let (_pause, selected, resume) =
        cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
    wire::write_frames(
        writer,
        vec![wire::simple_query_frame(&distinct_keys_query(
            earlier_key_bytes,
        ))],
    )
    .await;
    wait_for_partition_key(selected).await;
    let retained = shared_accounted_bytes(observer);
    let pressure = headroom.map(|headroom| {
        let bytes = SHARED_BUDGET
            .checked_sub(retained + headroom)
            .expect("shared budget for the competing request");
        let controls = observer.runtime().query_controls(Instant::now());
        let lease = controls
            .reserve_query_memory(bytes)
            .expect("reserve a competing request's shared memory");
        // The late REPEAT needs one 16 KiB buffer. The grouping conversion
        // admits two text-sized buffers while earlier partitions stay live.
        assert_eq!(SHARED_BUDGET - shared_accounted_bytes(observer), headroom);
        lease
    });
    resume.send(()).expect("resume the late partition key");
    let frames = response(reader).await;
    drop(pressure);
    (frames, retained)
}

fn shared_accounted_bytes(observer: &Cassie) -> usize {
    usize::try_from(
        observer
            .runtime()
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
    )
    .expect("accounted bytes")
}

async fn response(reader: &mut OwnedReadHalf) -> Frames {
    wire::read_frames_until_ready_within(reader, Duration::from_secs(5)).await
}

async fn wait_for_partition_key(selected: std::sync::mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || selected.recv_timeout(Duration::from_secs(5)))
        .await
        .expect("partition key observer")
        .expect("scalar window reached its late partition key");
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

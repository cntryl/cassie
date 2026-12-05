//! A partial pgwire request competes with ordinary traffic on another connection.

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::runtime::RuntimeState;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const SHARED_BYTES: usize = 16 * 1024;
const TEXT_BYTES: usize = 128;
type Frames = Vec<(u8, Vec<u8>)>;

#[test]
fn should_restore_simple_parse_and_bind_admission_after_another_connection_disconnects() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.query_memory_budget_bytes = SHARED_BYTES;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(SHARED_BYTES);
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");

    // Act
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(probe_overlapping_requests(cassie));

    // Assert
    for (frames, code) in [
        (&result.query_denied, "54000"),
        (&result.parse_denied, "53200"),
        (&result.bind_denied, "54000"),
    ] {
        assert_eq!(wire::error_code(frames).as_deref(), Some(code));
        assert!(
            !frames
                .iter()
                .any(|(tag, _)| matches!(*tag, b'1' | b'2' | b'T' | b'D'))
        );
        assert_eq!(frames.last(), Some(&(b'Z', vec![b'I'])));
    }
    assert_eq!(wire::error_code(&result.query_admitted), None);
    assert_eq!(
        wire::data_rows(&result.query_admitted),
        vec![vec![Some(TEXT_BYTES.to_string())]]
    );
    assert_eq!(
        result.parse_admitted,
        vec![(b'1', vec![]), (b'Z', vec![b'I'])]
    );
    assert_eq!(wire::error_code(&result.bind_admitted), None);
    assert_eq!(
        wire::data_rows(&result.bind_admitted),
        vec![vec![Some(TEXT_BYTES.to_string())]]
    );
    assert_eq!(result.remaining, 0);
}

struct RequestOutcomes {
    query_denied: Frames,
    parse_denied: Frames,
    bind_denied: Frames,
    query_admitted: Frames,
    parse_admitted: Frames,
    bind_admitted: Frames,
    remaining: u64,
}

async fn probe_overlapping_requests(cassie: Cassie) -> RequestOutcomes {
    let runtime = Arc::clone(cassie.runtime());
    let server = wire::spawn_server(cassie).await;
    let mut borrower = connect(server.addr).await;
    let mut probe = connect(server.addr).await;

    let prepared = cycle(
        &mut probe,
        vec![
            wire::parse_frame_with_types("named", "SELECT length($1::TEXT)", &[25]),
            wire::sync_frame(),
        ],
    )
    .await;
    assert_eq!(prepared, vec![(b'1', vec![]), (b'Z', vec![b'I'])]);
    let idle = live_bytes(&runtime);
    let idle_bytes = usize::try_from(idle).expect("small prepared statement");

    let hold_text = "h".repeat(SHARED_BYTES - idle_bytes - 64 - "SELECT ''".len() - 1);
    let held_frame = wire::simple_query_frame(&format!("SELECT '{hold_text}'"));
    let held_bytes = u64::try_from(held_frame.len() - 5).expect("small input");
    borrower
        .1
        .write_all(&held_frame[..6])
        .await
        .expect("send frame header and first byte");
    wait_for_live_bytes(&runtime, idle + held_bytes).await;

    let text = "x".repeat(TEXT_BYTES);
    let sql = format!("SELECT length('{text}')");
    let query_denied = cycle(&mut probe, vec![wire::simple_query_frame(&sql)]).await;
    let parse_denied = cycle(
        &mut probe,
        vec![wire::parse_frame("wide", &sql), wire::sync_frame()],
    )
    .await;
    let bind_denied = cycle(
        &mut probe,
        vec![
            wire::bind_frame("p", "named", &[text.as_str()]),
            wire::sync_frame(),
        ],
    )
    .await;
    assert_eq!(live_bytes(&runtime), idle + held_bytes);

    drop(borrower);
    wait_for_live_bytes(&runtime, idle).await;
    let query_admitted = cycle(&mut probe, vec![wire::simple_query_frame(&sql)]).await;
    let parse_admitted = cycle(
        &mut probe,
        vec![wire::parse_frame("wide", &sql), wire::sync_frame()],
    )
    .await;
    let bind_admitted = cycle(
        &mut probe,
        vec![
            wire::bind_frame("p", "named", &[text.as_str()]),
            wire::execute_frame("p"),
            wire::sync_frame(),
        ],
    )
    .await;
    let closed = cycle(
        &mut probe,
        vec![
            wire::close_portal_frame("p"),
            wire::close_statement_frame("wide"),
            wire::close_statement_frame("named"),
            wire::sync_frame(),
        ],
    )
    .await;
    assert_eq!(wire::error_code(&closed), None);
    let remaining = live_bytes(&runtime);
    drop(probe);
    server.stop().await;

    RequestOutcomes {
        query_denied,
        parse_denied,
        bind_denied,
        query_admitted,
        parse_admitted,
        bind_admitted,
        remaining,
    }
}

type Connection = (OwnedReadHalf, OwnedWriteHalf);

async fn connect(address: SocketAddr) -> Connection {
    let mut io = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect to pgwire")
        .into_split();
    wire::complete_startup(&mut io.0, &mut io.1).await;
    io
}

async fn cycle((reader, writer): &mut Connection, messages: Vec<Vec<u8>>) -> Frames {
    wire::write_frames(writer, messages).await;
    wire::read_frames_until_ready_within(reader, Duration::from_secs(5)).await
}

fn live_bytes(runtime: &RuntimeState) -> u64 {
    runtime
        .snapshot()
        .query
        .shared_current_accounted_memory_bytes
}

async fn wait_for_live_bytes(runtime: &RuntimeState, expected: u64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while live_bytes(runtime) != expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("frontend reached the intended ownership boundary");
}

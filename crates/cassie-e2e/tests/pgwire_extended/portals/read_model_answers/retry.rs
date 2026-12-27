use std::num::NonZeroUsize;
use std::sync::mpsc;

use cassie::app::transport::portal::test_hooks::{at_next_join_retry, JoinRetryEvent};
use cassie::runtime::{RuntimeMetricsSnapshot, RuntimeState};
use tokio::io::AsyncBufReadExt as _;
use tokio::sync::mpsc as async_mpsc;

use super::{
    assert_complete, block_on, fixture_config, fixture_from_config, text_rows, wire, Connection,
    Frames, SHARED_BUDGET,
};
use crate::single_worker::ANSWER_LIMIT;

const JOIN: &str = "SELECT i.cents, t.region FROM invoice AS i JOIN team AS t ON t.id = i.team_id
                    WHERE i.tenant = 7 AND i.id BETWEEN 1 AND 8 AND t.tenant = 7
                    ORDER BY i.id";

async fn bind_join(reader: &mut Connection) {
    reader
        .send(vec![
            wire::parse_frame("retry_stmt", JOIN),
            wire::bind_frame("retry_portal", "retry_stmt", &[]),
            wire::describe_portal_frame("retry_portal"),
            wire::sync_frame(),
        ])
        .await;
    let setup = reader.ready().await;
    assert_eq!(
        setup.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        b"12TZ"
    );
}

async fn next_event(events: &mut async_mpsc::UnboundedReceiver<JoinRetryEvent>) -> JoinRetryEvent {
    tokio::time::timeout(ANSWER_LIMIT, events.recv())
        .await
        .expect("join reached the probe")
        .expect("join reported an event")
}

async fn assert_no_execute_output(reader: &mut Connection) {
    tokio::select! {
        biased;
        output = reader.reader.fill_buf() => panic!("Execute sent bytes before the retry: {output:?}"),
        () = std::future::ready(()) => (),
    }
}

fn assert_pinned_rows(frames: &Frames) {
    assert_complete(frames, b"SELECT 5\0", b"T");
    assert_eq!(
        frames.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        b"DDDDDCZ"
    );
    assert_eq!(
        wire::data_rows(frames),
        text_rows(&[
            [Some("20"), Some("east")],
            [Some("20"), Some("east")],
            [Some("-5"), Some("east")],
            [None, None],
            [Some("0"), Some("east")],
        ])
    );
}

async fn assert_fresh_rows(writer: &mut Connection) {
    let fresh = writer.statement(JOIN).await;
    assert_complete(&fresh, b"SELECT 4\0", b"I");
    assert_eq!(
        wire::data_rows(&fresh),
        text_rows(&[
            [Some("20"), Some("east")],
            [Some("28"), Some("east")],
            [Some("-5"), Some("east")],
            [None, None],
        ])
    );
}

async fn assert_retired(
    reader: &mut Connection,
    runtime: &RuntimeState,
    idle: &RuntimeMetricsSnapshot,
) {
    let committed = reader.statement("COMMIT").await;
    assert_complete(&committed, b"COMMIT\0", b"I");
    reader
        .send(vec![
            wire::close_statement_frame("retry_stmt"),
            wire::sync_frame(),
        ])
        .await;
    let closed = reader.ready().await;
    let retired = runtime.snapshot();
    assert_eq!(
        closed.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        b"3Z"
    );
    assert_eq!(retired.pgwire.portals, idle.pgwire.portals);
    assert_eq!(
        retired.pgwire.prepared_statements,
        idle.pgwire.prepared_statements
    );
    assert_eq!(
        retired.query.shared_current_accounted_memory_bytes,
        idle.query.shared_current_accounted_memory_bytes
    );
    assert_eq!(retired.query.current_accounted_memory_bytes, 0);
    assert_eq!(retired.runtime.active_operator_workers, 0);
    assert_eq!(retired.runtime.running_queries, 0);
}

/// Refs #1867
#[test]
fn should_publish_the_pinned_join_once_after_a_private_output_refusal() {
    // Arrange
    block_on(async {
        let mut config = fixture_config(NonZeroUsize::new(SHARED_BUDGET));
        config.limits.vectorized_joins_enabled = false;
        config.limits.max_query_workers = 2;
        let cassie = fixture_from_config("", config);
        let runtime = cassie.runtime();
        let server = wire::spawn_server(cassie.clone()).await;
        let mut reader = Connection::open(&server).await;
        let mut writer = Connection::open(&server).await;
        writer
            .statement("CREATE INDEX invoice_retry_tenant_id ON invoice(tenant, id)")
            .await;
        reader
            .statement("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await;
        let idle = runtime.snapshot();
        bind_join(&mut reader).await;
        let before = runtime.snapshot();
        let (entered, mut events) = async_mpsc::unbounded_channel();
        let (resume, released) = mpsc::channel();
        let mut paused = Some(released);
        let _probe = at_next_join_retry(&cassie, move |event| {
            let pause = match event {
                JoinRetryEvent::Retry { .. } => paused.take(),
                JoinRetryEvent::Refused { .. } => None,
            };
            if let (Ok(()), Some(released)) = (entered.send(event), pause) {
                let _ = released.recv_timeout(ANSWER_LIMIT);
            }
        });

        // Act
        reader
            .send(vec![
                wire::execute_frame("retry_portal"),
                wire::sync_frame(),
            ])
            .await;
        let refused = next_event(&mut events).await;
        let retry = next_event(&mut events).await;
        let unpublished = runtime.snapshot();
        writer.statement("BEGIN").await;
        writer
            .statement("UPDATE invoice SET cents = 28 WHERE id = 2")
            .await;
        writer.statement("DELETE FROM invoice WHERE id = 8").await;
        writer.statement("COMMIT").await;
        assert_no_execute_output(&mut reader).await;
        let before_resume = runtime.snapshot();
        resume.send(()).expect("release the retry");
        let frames = reader.ready().await;
        let completed = runtime.snapshot();

        // Assert
        assert_eq!(
            refused,
            JoinRetryEvent::Refused {
                private_rows: 1,
                refusals: 1
            }
        );
        assert_eq!(retry, JoinRetryEvent::Retry { refusals: 1 });
        assert_eq!(
            events.try_recv(),
            Err(async_mpsc::error::TryRecvError::Disconnected)
        );
        assert_eq!(unpublished.joins.executions, before.joins.executions);
        assert_eq!(
            unpublished.joins.output_rows_total,
            before.joins.output_rows_total
        );
        assert_eq!(
            unpublished.read_paths.range_scans,
            before.read_paths.range_scans
        );
        assert_eq!(completed.joins.executions, before.joins.executions + 1);
        assert_eq!(
            completed.joins.output_rows_total,
            before.joins.output_rows_total + 5
        );
        assert_eq!(completed.joins.last_strategy, "indexed_join_chain");
        assert_eq!(
            completed.read_paths.range_scans,
            before_resume.read_paths.range_scans + 1
        );
        assert_pinned_rows(&frames);
        assert_retired(&mut reader, runtime, &idle).await;
        assert_fresh_rows(&mut writer).await;
        server.stop().await;
    });
}

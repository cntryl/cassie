//! Worker counts at the simple-query boundary, with the real connection task.

use super::{assert_idle, assert_row, run_test, Client, Pause, WireHarness, WorkerBoundary};
use crate::app::Cassie;
use crate::types::Value;
use std::cell::Cell;

thread_local! {
    // Native commit generation is process-wide. Unrelated tests can advance it
    // between the clean sweep and the wire read. Override just that observation
    // once, on this current-thread fixture, for this Cassie instance.
    static CLEAN_ONCE: Cell<Option<*const Cassie>> = const { Cell::new(None) };
}

struct CleanOnce;

impl CleanOnce {
    fn arm(cassie: &Cassie) -> Self {
        cassie.run_deferred_schema_cleanup().unwrap();
        assert_eq!(cassie.midge.pending_schema_cleanups().unwrap(), []);
        assert!(CLEAN_ONCE
            .replace(Some(std::ptr::from_ref(cassie)))
            .is_none());
        Self
    }
}

impl Drop for CleanOnce {
    fn drop(&mut self) {
        CLEAN_ONCE.set(None);
    }
}

pub(in crate::pgwire::connection) fn take_clean_observation(cassie: &Cassie) -> bool {
    CLEAN_ONCE.with(|clean| {
        if clean.get() != Some(std::ptr::from_ref(cassie)) {
            return false;
        }
        clean.take().is_some()
    })
}

fn starts(cassie: &Cassie) -> (u64, u64) {
    let counters = cassie.runtime().snapshot().pgwire.blocking_started_total;
    let count = |name: &str| counters.get(name).copied().unwrap_or_default();
    (count("pgwire_copy_parse"), count("pgwire_simple_query"))
}

async fn assert_clean_transaction_dispatch(
    cassie: &Cassie,
    client: &mut Client,
    sql: &[u8],
    command: &[u8],
    ready: u8,
    expected_copy_workers: u64,
) {
    let _clean = CleanOnce::arm(cassie);
    let (copy, query) = starts(cassie);
    client.simple(sql).await;
    let frames = client.through_ready().await;
    assert_transaction_reply(&frames, command, ready);
    assert_eq!(starts(cassie), (copy + expected_copy_workers, query + 1));
}

fn assert_transaction_reply(frames: &[(u8, Vec<u8>)], command: &[u8], ready: u8) {
    assert!(frames.iter().all(|(tag, _)| *tag != b'E'), "{frames:?}");
    let commands: Vec<_> = frames
        .iter()
        .filter_map(|(tag, body)| (*tag == b'C').then_some(body.as_slice()))
        .collect();
    assert_eq!(commands, [command]);
    let (tag, status) = frames.last().expect("ReadyForQuery");
    assert_eq!(*tag, b'Z');
    assert_eq!(status.as_slice(), &[ready]);
}

/// Refs #1630
#[test]
fn should_skip_clean_copy_probe_for_successful_transaction_controls() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let cassie = &harness.cassie;
        let commands = [
            (b"BEGIN\0".as_slice(), b"COMMIT\0".as_slice(), 7),
            (
                b"sTaRt TrAnSaCtIoN\0".as_slice(),
                b"END WORK\0".as_slice(),
                9,
            ),
        ];

        for (begin, commit, value) in commands {
            // Act
            assert_clean_transaction_dispatch(cassie, &mut client, begin, b"BEGIN\0", b'T', 0)
                .await;
            assert_clean_transaction_dispatch(
                cassie,
                &mut client,
                b"SeT LoCaL statement_timeout = '10s'\0",
                b"SET\0",
                b'T',
                0,
            )
            .await;
            let insert = format!("INSERT INTO wire_commit_rows VALUES ({value})\0");
            assert_clean_transaction_dispatch(
                cassie,
                &mut client,
                insert.as_bytes(),
                b"INSERT 0 1\0",
                b'T',
                1,
            )
            .await;
            let read = format!("SELECT id FROM wire_commit_rows WHERE id = {value}");
            let outside_before_commit = harness.query(&read).expect("staged row is private");
            assert_clean_transaction_dispatch(cassie, &mut client, commit, b"COMMIT\0", b'I', 0)
                .await;
            let outside_after_commit = harness.query(&read).expect("read committed row");

            // Assert
            assert_eq!(outside_before_commit.rows(), &[] as &[Vec<Value>]);
            assert_eq!(outside_after_commit.rows(), &[vec![Value::Int64(value)]]);
        }
        harness.stop().await;
    });
}

/// Refs #1630
#[test]
fn should_keep_copy_probe_for_commit_of_a_failed_transaction() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let cassie = &harness.cassie;
        client.simple(b"BEGIN\0").await;
        assert_transaction_reply(&client.through_ready().await, b"BEGIN\0", b'T');
        client
            .simple(b"SELECT * FROM absent_copy_probe_relation\0")
            .await;
        let failed = client.through_ready().await;
        assert!(failed.iter().any(|(tag, _)| *tag == b'E'));
        assert_eq!(
            failed.last().expect("failed ReadyForQuery").1.as_slice(),
            b"E"
        );

        // Act
        let _clean = CleanOnce::arm(cassie);
        let (copy, query) = starts(cassie);
        client.simple(b"COMMIT\0").await;
        let rolled_back = client.through_ready().await;

        // Assert
        assert_transaction_reply(&rolled_back, b"ROLLBACK\0", b'I');
        assert_eq!(starts(cassie), (copy + 1, query + 1));
        harness.stop().await;
    });
}

/// Refs #1630
#[test]
fn should_finish_deferred_cleanup_before_the_explicit_commit_worker() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let cassie = &harness.cassie;
        client.simple(b"BEGIN\0").await;
        assert_transaction_reply(&client.through_ready().await, b"BEGIN\0", b'T');
        let held = cassie.begin_schema_epoch_guard_for_diagnostics();
        cassie
            .midge
            .defer_drop_view(
                "public.retired_before_commit",
                cassie.runtime().schema_epoch(),
            )
            .unwrap();
        cassie.run_deferred_schema_cleanup().unwrap();
        let blocked = cassie.midge.pending_schema_cleanups().unwrap();
        let mut pause = Pause::install(cassie, "pgwire_simple_query", WorkerBoundary::Before);
        let (copy, query) = starts(cassie);

        // Act
        drop(held);
        client.simple(b"COMMIT\0").await;
        pause.wait().await;
        let pending = cassie.midge.pending_schema_cleanups().unwrap();
        let after = starts(cassie);
        pause.release();
        let committed = client.through_ready().await;

        // Assert
        assert_eq!(blocked.len(), 1);
        assert_eq!(pending, []);
        assert_eq!(after, (copy + 1, query + 1));
        assert_transaction_reply(&committed, b"COMMIT\0", b'I');
        harness.stop().await;
    });
}

/// Refs #2096
#[test]
fn should_dispatch_only_the_query_worker_for_a_clean_single_read() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let statements = [
            b"  sElEcT 7;\0".as_slice(),
            b"/* leading comment */ WITH t AS (SELECT 7 AS id) SELECT id FROM t\0",
        ];

        // Act
        let mut observations = Vec::new();
        for sql in statements {
            let _clean = CleanOnce::arm(&harness.cassie);
            let before = starts(&harness.cassie);
            client.simple(sql).await;
            let frames = client.through_ready().await;
            observations.push((before, starts(&harness.cassie), frames));
        }

        // Assert
        for ((copy, query), after, frames) in observations {
            assert_row(&frames, b'7');
            assert_eq!(after, (copy, query + 1));
        }
        harness.stop().await;
    });
}

/// Refs #2096
#[test]
fn should_finish_pending_schema_cleanup_before_the_read_worker_starts() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let cassie = &harness.cassie;
        cassie.run_deferred_schema_cleanup().unwrap();
        let held = cassie.begin_schema_epoch_guard_for_diagnostics();
        cassie
            .midge
            .defer_drop_view("public.retired", cassie.runtime().schema_epoch())
            .unwrap();
        cassie.run_deferred_schema_cleanup().unwrap();
        let blocked = cassie.midge.pending_schema_cleanups().unwrap();
        let mut pause = Pause::install(cassie, "pgwire_simple_query", WorkerBoundary::Before);
        let (copy, query) = starts(cassie);

        // Act
        drop(held);
        client.simple(b"SELECT 7\0").await;
        pause.wait().await;
        let pending = cassie.midge.pending_schema_cleanups().unwrap();
        let after = starts(cassie);
        pause.release();
        let frames = client.through_ready().await;

        // Assert
        assert_eq!(blocked.len(), 1);
        assert_eq!(pending, []);
        assert_eq!(after, (copy + 1, query + 1));
        assert_row(&frames, b'7');
        harness.stop().await;
    });
}

/// Refs #2096
#[test]
fn should_keep_copy_dispatch_given_streaming_or_an_open_transaction() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let cassie = &harness.cassie;
        let _clean = CleanOnce::arm(cassie);
        let (copy, query) = starts(cassie);

        // Act
        client
            .simple(b"/* leading comment */ cOpY wire_commit_rows TO STDOUT\0")
            .await;
        let exported = client.through_ready().await;
        let after_export = starts(cassie);
        client.simple(b"BEGIN\0").await;
        let begin = client.through_ready().await;
        let before_read = starts(cassie);
        client.simple(b"SELECT 7\0").await;
        let read = client.through_ready().await;
        let after_read = starts(cassie);

        // Assert
        assert_idle(&exported);
        assert_eq!(exported[0].0, b'H');
        assert_eq!(after_export, (copy + 1, query));
        assert_eq!(begin.last().unwrap().1.as_slice(), b"T");
        assert_eq!(read.last().unwrap().1.as_slice(), b"T");
        assert!(read.iter().any(|(tag, _)| *tag == b'D'));
        assert_eq!(after_read, (before_read.0 + 1, before_read.1 + 1));
        harness.stop().await;
    });
}

/// Refs #2096
#[cfg(debug_assertions)]
#[test]
fn should_report_retryable_copy_probe_refusal_before_select_preflight() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let clean = CleanOnce::arm(&harness.cassie);
        super::super::blocking::arm_next_retryable_failure_for_test(&harness.cassie, "refused");
        let (copy, query) = starts(&harness.cassie);

        // Act
        client.simple(b"SELECT FROM\0").await;
        let refused = client.through_ready().await;
        let after = starts(&harness.cassie);
        drop(clean);
        client.simple(b"SELECT 7\0").await;
        let next = client.through_ready().await;

        // Assert
        assert_idle(&refused);
        assert_eq!(refused[0].0, b'E');
        assert!(refused[0]
            .1
            .split(|byte| *byte == 0)
            .any(|field| field == b"C57P03"));
        assert_eq!(after, (copy + 1, query));
        assert_row(&next, b'7');
        harness.stop().await;
    });
}

/// Refs #2096
#[test]
fn should_recheck_recovery_at_execution_after_skipping_the_copy_worker() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        let cassie = &harness.cassie;
        let _clean = CleanOnce::arm(cassie);
        let mut pause = Pause::install(cassie, "pgwire_simple_query", WorkerBoundary::Before);
        let (copy, query) = starts(cassie);

        // Act
        client.simple(b"SELECT 7\0").await;
        pause.wait().await;
        cassie.midge.latch_storage_recovery_required_for_test();
        pause.release();
        let frames = client.through_ready().await;

        // Assert
        assert_eq!(starts(cassie), (copy, query + 1));
        assert_idle(&frames);
        assert_eq!(frames[0].0, b'E');
        assert!(frames[0]
            .1
            .split(|byte| *byte == 0)
            .any(|field| field == b"C58030"));
        harness.stop().await;
    });
}

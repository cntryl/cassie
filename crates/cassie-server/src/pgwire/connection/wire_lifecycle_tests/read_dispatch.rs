//! Worker counts at the simple-query boundary, with the real connection task.

use super::{assert_idle, assert_row, run_test, Pause, WireHarness, WorkerBoundary};
use crate::app::Cassie;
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
        assert!(cassie.midge.pending_schema_cleanups().unwrap().is_empty());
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
        assert!(pending.is_empty());
        assert_eq!(after, (copy + 1, query + 1));
        assert_row(&frames, b'7');
        harness.stop().await;
    });
}

/// Refs #2096
#[test]
fn should_keep_copy_dispatch_for_streaming_and_in_transaction_reads() {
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

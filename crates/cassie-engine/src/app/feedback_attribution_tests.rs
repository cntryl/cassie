//! Operator feedback charges a read only for the work its own statement did.
//!
//! Another session's plan promotion writes Temp storage; while a reader is
//! paused between its joined sources, that write must not appear as the
//! reader's temporary writes, spill or memory pressure.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::app::local_test_storage::LocalTestCassie;
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::runtime::RuntimeFeedbackRecord;
use crate::types::Value;

const READER: &str =
    "SELECT l.n, r.n FROM feedback_left l LEFT JOIN feedback_right r ON l.id = r.id";
const OTHER: &str = "SELECT n FROM feedback_other";

/// Local storage: plan promotion writes CF2, which memory storage omits (#1910).
fn fixture_with(config: CassieRuntimeConfig) -> LocalTestCassie {
    let cassie = LocalTestCassie::start("feedback-attribution", config);
    let setup = cassie.create_session("setup", None);
    for sql in [
        "CREATE TABLE feedback_left (id INT, n INT)",
        "CREATE TABLE feedback_right (id INT, n INT)",
        "CREATE TABLE feedback_other (n INT)",
        "INSERT INTO feedback_left VALUES (1, 10)",
        "INSERT INTO feedback_right VALUES (1, 20)",
        "INSERT INTO feedback_other VALUES (30)",
    ] {
        cassie.execute_sql(&setup, sql, vec![]).expect(sql);
    }
    cassie
}

fn fixture() -> LocalTestCassie {
    let mut config = CassieRuntimeConfig::default();
    // Every read must execute and record feedback, never replay a cached result.
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    fixture_with(config)
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn temp_writes(cassie: &Cassie) -> u64 {
    cassie.runtime.snapshot().storage.temp.writes
}

/// The feedback of every key over the reader's relations.
fn reader_feedback(cassie: &Cassie) -> Vec<RuntimeFeedbackRecord> {
    let records = cassie
        .runtime
        .feedback_records_for_persistence()
        .into_iter()
        .filter(|(key, _)| {
            [key.collection.as_str()]
                .into_iter()
                .chain(key.relation_set.iter().map(String::as_str))
                .any(|relation| {
                    relation.contains("feedback_left") || relation.contains("feedback_right")
                })
        })
        .map(|(_, record)| record)
        .collect::<Vec<_>>();
    assert!(!records.is_empty(), "the reader recorded feedback");
    records
}

fn temp_views(records: &[RuntimeFeedbackRecord]) -> Vec<(u64, u64, u64, u64)> {
    records
        .iter()
        .map(|record| {
            (
                record.temp_writes_total,
                record.stable_temp_writes_total,
                record.spill_samples,
                record.memory_pressure_samples,
            )
        })
        .collect()
}

fn joined() -> Vec<Vec<Value>> {
    vec![vec![Value::Int64(10), Value::Int64(20)]]
}

#[test]
fn should_keep_read_feedback_clean_when_another_session_promotes_before_execution() {
    // Arrange
    let cassie = fixture();
    let reader = cassie.create_session("reader", None);
    let other = cassie.create_session("other", None);
    rows(&cassie, &other, OTHER);
    let before = temp_writes(&cassie);
    let promoted = rows(&cassie, &other, OTHER);
    let promotion_writes = temp_writes(&cassie) - before;

    // Act
    let answer = rows(&cassie, &reader, READER);

    // Assert
    assert_eq!(promotion_writes, 1, "the second request promotes its plan");
    assert_eq!(promoted, vec![vec![Value::Int64(30)]]);
    assert_eq!(answer, joined());
    let feedback = reader_feedback(&cassie);
    assert!(
        temp_views(&feedback)
            .iter()
            .all(|view| *view == (0, 0, 0, 0)),
        "{feedback:?}"
    );
}

#[test]
fn should_isolate_read_feedback_when_another_session_promotes_a_plan_during_execution() {
    // Arrange
    let cassie = fixture();
    let reader = cassie.create_session("reader", None);
    let other = cassie.create_session("other", None);
    rows(&cassie, &other, OTHER);
    let promoted = Arc::new(AtomicBool::new(false));
    let probe = {
        let (cassie, promoted) = (Arc::clone(&cassie), Arc::clone(&promoted));
        crate::executor::JoinReadProbe::install(move || {
            let answer = rows(&cassie, &other, OTHER);
            assert_eq!(answer, vec![vec![Value::Int64(30)]]);
            promoted.store(true, Ordering::SeqCst);
        })
    };
    let before = temp_writes(&cassie);

    // Act
    let answer = rows(&cassie, &reader, READER);
    drop(probe);

    // Assert
    assert!(
        promoted.load(Ordering::SeqCst),
        "promotion ran between the joined sources"
    );
    assert_eq!(
        temp_writes(&cassie) - before,
        1,
        "exactly one global Temp write"
    );
    assert_eq!(answer, joined());
    let feedback = reader_feedback(&cassie);
    assert!(
        temp_views(&feedback)
            .iter()
            .all(|view| *view == (0, 0, 0, 0)),
        "{feedback:?}"
    );
}

#[test]
fn should_charge_a_read_for_the_storage_reads_of_its_own_statement() {
    // Arrange
    let cassie = fixture();
    let reader = cassie.create_session("reader", None);

    // Act
    let answer = rows(&cassie, &reader, READER);

    // Assert
    let feedback = reader_feedback(&cassie);
    assert_eq!(answer, joined());
    assert!(
        feedback
            .iter()
            .all(|record| record.executions == 1 && record.storage_reads_total > 0),
        "{feedback:?}"
    );
}

#[test]
fn should_record_memory_pressure_when_the_statement_is_refused_memory() {
    // Arrange
    let cassie = fixture();
    let reader = cassie.create_session("reader", None);
    let wide = (2..200)
        .map(|n| format!("({n}, {n})"))
        .collect::<Vec<_>>()
        .join(", ");
    rows(
        &cassie,
        &reader,
        &format!("INSERT INTO feedback_right VALUES {wide}"),
    );
    rows(
        &cassie,
        &reader,
        &format!("INSERT INTO feedback_left VALUES {wide}"),
    );
    let mut limits = cassie.runtime.limits().clone();
    limits.query_memory_budget_bytes = 4 * 1024;
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &limits,
        std::time::Instant::now(),
    );

    // Act
    let outcome = cassie.execute_sql_with_controls(
        &reader,
        READER,
        vec![],
        cassie_runtime::cache::ExecutionMode::SimpleQuery,
        &controls,
    );

    // Assert
    assert!(
        outcome.is_err(),
        "a 4 KiB budget refuses the joined sources"
    );
    assert!(controls.request_memory().budget_refusal_revision() > 0);
    let feedback = reader_feedback(&cassie);
    assert!(
        feedback.iter().all(|record| record.errors_total == 1
            && (
                record.temp_writes_total,
                record.spill_samples,
                record.memory_pressure_samples
            ) == (0, 0, 1)),
        "{feedback:?}"
    );
}

#[test]
fn should_charge_a_canceled_read_only_for_its_own_failure() {
    // Arrange
    let cassie = fixture();
    let reader = cassie.create_session("reader", None);
    let other = cassie.create_session("other", None);
    rows(&cassie, &other, OTHER);
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let probe = {
        let (cassie, cancellation) = (Arc::clone(&cassie), cancellation.clone());
        crate::executor::JoinReadProbe::install(move || {
            rows(&cassie, &other, OTHER);
            cancellation.cancel();
        })
    };
    let before = temp_writes(&cassie);

    // Act
    let outcome = cassie.execute_sql_with_cancellation(&reader, READER, vec![], &cancellation);
    drop(probe);

    // Assert
    assert!(outcome.is_err(), "the reader observed its cancellation");
    assert_eq!(
        temp_writes(&cassie) - before,
        1,
        "the other session promoted"
    );
    let feedback = reader_feedback(&cassie);
    assert!(
        feedback.iter().all(|record| record.errors_total == 1
            && record.spill_samples == 0
            && record.memory_pressure_samples == 0
            && record.temp_writes_total == 0),
        "{feedback:?}"
    );
}

#[test]
fn should_keep_isolated_samples_clean_across_a_storage_reload() {
    // Arrange
    let cassie = fixture();
    let reader = cassie.create_session("reader", None);
    let other = cassie.create_session("other", None);
    rows(&cassie, &other, OTHER);
    let probe = {
        let cassie = Arc::clone(&cassie);
        crate::executor::JoinReadProbe::install(move || {
            rows(&cassie, &other, OTHER);
        })
    };
    rows(&cassie, &reader, READER);
    drop(probe);
    cassie.flush_runtime_feedback().expect("flush feedback");

    // Act
    cassie
        .reload_feedback_from_storage_for_diagnostics()
        .expect("reload feedback");

    // Assert
    let feedback = reader_feedback(&cassie);
    assert!(
        feedback.iter().all(|record| record.executions == 1
            && record.storage_reads_total > 0
            && (
                record.stable_temp_writes_total,
                record.spill_samples,
                record.memory_pressure_samples
            ) == (0, 0, 0)),
        "{feedback:?}"
    );
}

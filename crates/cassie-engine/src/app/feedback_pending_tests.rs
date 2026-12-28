//! Operator feedback persistence laws: a read records feedback in memory and
//! queues it; only a flush writes it to storage.

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};

const READ: &str = "SELECT title FROM feedback_queue_rows WHERE title = 'alpha'";

fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    // Every read must execute and record feedback, never replay a cached result.
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE feedback_queue_rows (title TEXT)",
        "INSERT INTO feedback_queue_rows (title) VALUES ('alpha'), ('beta')",
    ] {
        assert!(cassie.execute_sql(&session, sql, vec![]).is_ok(), "{sql}");
    }
    (cassie, session)
}

fn read(cassie: &Cassie, session: &CassieSession) {
    assert!(cassie.execute_sql(session, READ, vec![]).is_ok(), "{READ}");
}

fn schema_writes(cassie: &Cassie) -> u64 {
    cassie.metrics()["storage"]["schema"]["writes"]
        .as_u64()
        .expect("schema write counter")
}

fn persisted_records(cassie: &Cassie) -> usize {
    cassie
        .midge
        .list_runtime_feedback_records()
        .expect("list persisted feedback")
        .len()
}

#[test]
fn should_not_write_storage_when_a_read_records_feedback() {
    // Arrange
    let (cassie, session) = fixture();
    read(&cassie, &session);
    let writes_before = schema_writes(&cassie);

    // Act
    read(&cassie, &session);

    // Assert
    assert_eq!(schema_writes(&cassie), writes_before);
}

#[test]
fn should_persist_queued_feedback_when_flushed() {
    // Arrange
    let (cassie, session) = fixture();
    read(&cassie, &session);
    let queued_only = persisted_records(&cassie);

    // Act
    let flushed = cassie.flush_runtime_feedback();

    // Assert
    assert!(flushed.is_ok());
    assert_eq!(queued_only, 0);
    assert!(persisted_records(&cassie) > 0);
}

#[test]
fn should_persist_queued_feedback_at_shutdown() {
    // Arrange
    let (cassie, session) = fixture();
    read(&cassie, &session);

    // Act
    cassie.shutdown();

    // Assert
    assert!(persisted_records(&cassie) > 0);
}

#[test]
fn should_discard_queued_feedback_when_the_schema_epoch_advances() {
    // Arrange
    let (cassie, session) = fixture();
    read(&cassie, &session);

    // Act
    let bumped = cassie.bump_schema_epoch_and_invalidate_query_cache();
    let flushed = cassie.flush_runtime_feedback();

    // Assert
    assert!(bumped.is_ok() && flushed.is_ok());
    assert_eq!(persisted_records(&cassie), 0);
}

/// Refs #1856.
#[test]
fn should_persist_every_observation_when_reads_overlap_a_flush() {
    // Arrange
    let (cassie, session) = fixture();
    read(&cassie, &session);
    let start = std::sync::Barrier::new(3);
    let reads = 4;

    // Act
    cassie
        .flush_pending_feedback(|| {
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    scope.spawn(|| {
                        let session = cassie.create_session("tester", None);
                        start.wait();
                        for _ in 0..reads {
                            read(&cassie, &session);
                        }
                    });
                }
                start.wait();
            });
        })
        .expect("overlapping flush");
    let first = cassie
        .midge
        .list_runtime_feedback_records()
        .expect("first flush");
    cassie.flush_runtime_feedback().expect("final flush");
    let persisted = cassie
        .midge
        .list_runtime_feedback_records()
        .expect("durable feedback");
    let live = cassie.runtime.feedback_records_for_persistence();

    // Assert
    let [(key, stored)] = persisted.as_slice() else {
        panic!("one shared read shape: {persisted:?}");
    };
    let [(live_key, record)] = live.as_slice() else {
        panic!("one live read shape: {live:?}");
    };
    let [(first_key, first_record)] = first.as_slice() else {
        panic!("one initial record: {first:?}");
    };
    assert_eq!(first_key, key);
    assert_eq!(first_record.executions, 1);
    assert_eq!(key, live_key);
    assert_eq!(stored.executions, 1 + 2 * reads);
    assert_eq!(stored.rows_out_total, stored.executions);
    assert_eq!(stored.errors_total, 0);
    assert_eq!(stored.executions, record.executions);
    assert_eq!(stored.rows_in_total, record.rows_in_total);
    assert_eq!(stored.rows_out_total, record.rows_out_total);
    assert_eq!(stored.storage_reads_total, record.storage_reads_total);
}

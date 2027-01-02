//! Retained snapshot admission, recovery and last-owner resource laws.

use std::time::{Duration, Instant};

use super::*;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::sql::ast::{TransactionIsolation, TransactionModes};
use cassie_runtime::backend_wait::{BackendScope, BackendWait, WaitKind};
use cassie_runtime::controls::QueryCancellationHandle;

fn fixture() -> (Cassie, CassieSession, ParsedStatement) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    session
        .begin_transaction_with_modes(
            Some(TransactionIsolation::RepeatableRead),
            TransactionModes {
                read_only: Some(true),
                deferrable: Some(false),
            },
        )
        .expect("read-only REPEATABLE READ");
    let parsed = crate::sql::parse_statement("SELECT 1").expect("constant SELECT");
    (cassie, session, parsed)
}

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

#[test]
fn should_leave_repeatable_read_unacquired_after_admission_failure() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let denied = controls(1);
    let admitted = controls(16 * 1024 * 1024);

    // Act
    let failure = cassie.prepare_transaction_read_view(&session, &parsed, &denied);
    let pending = session.repeatable_read_capture_generation();
    cassie
        .prepare_transaction_read_view(&session, &parsed, &admitted)
        .expect("retry admitted snapshot");

    // Assert
    assert!(matches!(failure, Err(CassieError::ResourceLimit(_))));
    assert!(pending.is_some());
    assert_eq!(denied.current_query_memory_bytes(), 0);
    assert!(session.repeatable_read_capture_generation().is_none());
    assert!(admitted.current_query_memory_bytes() > 0);
    session.rollback_transaction();
    assert_eq!(admitted.current_query_memory_bytes(), 0);
}

#[test]
fn should_retain_repeatable_read_charge_until_its_last_shared_owner() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let controls = controls(16 * 1024 * 1024);
    cassie
        .prepare_transaction_read_view(&session, &parsed, &controls)
        .expect("capture");
    let data = session
        .capture_statement_read(&cassie.midge, &cassie.default_database, &controls)
        .expect("share data owner");
    let catalog = session
        .transaction_catalog_snapshot()
        .expect("catalog owner");
    let charged = controls.current_query_memory_bytes();

    // Act
    session.commit_transaction();
    let held_after_commit = controls.current_query_memory_bytes();
    drop(data);
    let catalog_only = controls.current_query_memory_bytes();
    drop(catalog);

    // Assert
    assert!(charged > held_after_commit);
    assert!(held_after_commit > catalog_only);
    assert!(catalog_only > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reuse_repeatable_read_without_a_second_request_charge() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let first = controls(16 * 1024 * 1024);
    cassie
        .prepare_transaction_read_view(&session, &parsed, &first)
        .expect("first request");
    let second = controls(1);
    let retained = first.current_query_memory_bytes();

    // Act
    cassie
        .prepare_transaction_read_view(&session, &parsed, &second)
        .expect("retained view needs no second admission");

    // Assert
    assert_eq!(first.current_query_memory_bytes(), retained);
    assert_eq!(second.current_query_memory_bytes(), 0);
    drop(session);
    assert_eq!(first.current_query_memory_bytes(), 0);
}

#[test]
fn should_retain_snapshot_admission_after_the_originating_query_retires() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let first = controls(16 * 1024 * 1024);
    let running = cassie.runtime.begin_running_query();
    cassie
        .prepare_transaction_read_view(&session, &parsed, &first)
        .expect("capture");
    let charged = first.current_query_memory_bytes();
    cassie.runtime.record_query_memory(&first);
    let data = session
        .capture_statement_read(&cassie.midge, &cassie.default_database, &first)
        .expect("shared data owner");
    let catalog = session
        .transaction_catalog_snapshot()
        .expect("shared catalog owner");

    // Act
    drop(running);
    drop(first);
    let idle = cassie.runtime.snapshot();
    let later = controls(1);
    cassie
        .prepare_transaction_read_view(&session, &parsed, &later)
        .expect("later statement shares retained admission");
    let still_retained = cassie.runtime.snapshot();
    session.rollback_transaction();
    let shared = cassie.runtime.snapshot();
    drop(data);
    let catalog_only = cassie.runtime.snapshot();
    drop(catalog);
    let retired = cassie.runtime.snapshot();

    // Assert
    assert!(charged > 0);
    assert_eq!(idle.runtime.running_queries, 0);
    assert_eq!(idle.query.current_accounted_memory_bytes, charged as u64);
    assert_eq!(
        still_retained.query.current_accounted_memory_bytes,
        charged as u64
    );
    assert_eq!(later.current_query_memory_bytes(), 0);
    assert!(shared.query.current_accounted_memory_bytes < charged as u64);
    assert!(
        shared.query.current_accounted_memory_bytes
            > catalog_only.query.current_accounted_memory_bytes
    );
    assert!(catalog_only.query.current_accounted_memory_bytes > 0);
    assert_eq!(retired.query.current_accounted_memory_bytes, 0);
}

#[test]
fn should_preserve_repeatable_read_charge_through_failed_savepoint_recovery() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    session.create_savepoint("before_view").expect("savepoint");
    let controls = controls(16 * 1024 * 1024);
    cassie
        .prepare_transaction_read_view(&session, &parsed, &controls)
        .expect("capture after savepoint");
    let charged = controls.current_query_memory_bytes();

    // Act
    let canceled = QueryCancellationHandle::new();
    canceled.cancel();
    let failure = cassie.execute_sql_with_cancellation(&session, "SELECT 1", Vec::new(), &canceled);
    assert!(matches!(failure, Err(CassieError::QueryCanceled)));
    assert!(session.is_transaction_failed());
    session
        .rollback_to_savepoint("before_view")
        .expect("recover");
    let recovered = controls.current_query_memory_bytes();
    session.rollback_transaction();

    // Assert
    assert!(charged > 0);
    assert_eq!(recovered, charged);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_not_acquire_repeatable_read_after_cancel_or_deadline() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let canceled = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation,
    );
    let mut expired = controls(16 * 1024 * 1024);
    expired.deadline = Some(
        Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("past"),
    );

    // Act
    let cancel_result = cassie.prepare_transaction_read_view(&session, &parsed, &canceled);
    let deadline_result = cassie.prepare_transaction_read_view(&session, &parsed, &expired);

    // Assert
    assert!(matches!(cancel_result, Err(CassieError::QueryCanceled)));
    assert!(matches!(
        deadline_result,
        Err(CassieError::DeadlineExceeded)
    ));
    assert!(session.repeatable_read_capture_generation().is_some());
    assert_eq!(canceled.current_query_memory_bytes(), 0);
    assert_eq!(expired.current_query_memory_bytes(), 0);
}

mod indexes;

thread_local! {
    static PUBLICATION_WAIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
}

pub(super) fn before_publication_lock() {
    let callback = PUBLICATION_WAIT.with(|slot| slot.borrow_mut().take());
    if let Some(callback) = callback {
        callback();
    }
}

#[test]
fn should_cancel_repeatable_read_capture_while_publication_is_blocked() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let cassie = std::sync::Arc::new(cassie);
    let publication = cassie.catalog_publication.read();
    let worker_cassie = std::sync::Arc::clone(&cassie);
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let observed = controls.clone();
    let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        PUBLICATION_WAIT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                waiting_tx
                    .send(())
                    .expect("announce publication wait boundary");
                resume_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("resume capture");
            }));
        });
        let result = worker_cassie.prepare_transaction_read_view(&session, &parsed, &controls);
        let pending = session.repeatable_read_capture_generation().is_some();
        done_tx.send(()).expect("finished capture");
        (result, pending)
    });
    waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("capture reached held publication gate");

    // Act
    cancellation.cancel();
    resume_tx.send(()).expect("resume interrupted capture");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("cancellation retires without publication guard");
    let (result, pending) = worker.join().expect("capture worker");
    drop(publication);

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert!(pending);
    assert_eq!(observed.current_query_memory_bytes(), 0);
}

#[test]
fn should_select_encoding_descriptor_authority_for_each_isolation_scope() {
    // Arrange
    for repeatable in [false, true] {
        let (cassie, reader, _) = fixture();
        if !repeatable {
            reader.rollback_transaction();
        }
        let writer = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &writer,
                "CREATE TABLE rr_descriptor_authority (id INT)",
                Vec::new(),
            )
            .expect("create descriptor");
        let controls = controls(16 * 1024 * 1024);
        let owner = reader
            .capture_statement_read(&cassie.midge, &cassie.default_database, &controls)
            .expect("capture authority");
        cassie
            .execute_sql(
                &writer,
                "ALTER TABLE rr_descriptor_authority ADD COLUMN note TEXT",
                Vec::new(),
            )
            .expect("publish later descriptor");

        // Act
        let scope = crate::app::StatementReadScope::enter(Some(&owner));
        let schema = cassie
            .midge
            .row_schema("rr_descriptor_authority")
            .expect("selected encoding descriptor");
        drop(scope);

        // Assert
        assert_eq!(
            schema.fields.iter().any(|field| field.name == "note"),
            repeatable
        );
        assert!(cassie
            .catalog
            .get_schema("rr_descriptor_authority")
            .expect("current binding descriptor")
            .fields
            .iter()
            .any(|field| field.name == "note"));
    }
}

#[test]
fn should_hold_back_a_changing_statement_while_a_capture_waits_for_publication() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let cassie = std::sync::Arc::new(cassie);
    let running_statement = cassie.catalog_publication.read();
    let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
    let capture_cassie = std::sync::Arc::clone(&cassie);
    let capture = std::thread::spawn(move || {
        PUBLICATION_WAIT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                waiting_tx.send(()).expect("announce capture wait");
            }));
        });
        let result = capture_cassie.prepare_transaction_read_view(
            &session,
            &parsed,
            &controls(16 * 1024 * 1024),
        );
        (
            result.is_ok(),
            session.repeatable_read_capture_generation().is_none(),
        )
    });
    waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("capture is waiting for the publication guard");
    let statement_cassie = std::sync::Arc::clone(&cassie);
    let new_statement = std::thread::spawn(move || {
        let entry = statement_cassie
            .statement_resources
            .snapshot_intent
            .enter_statement(&controls(1024))
            .is_ok();
        let _publication = statement_cassie.catalog_publication.read();
        entry
    });
    let hang_guard = Instant::now() + Duration::from_secs(4);
    let mut held_back = false;
    while !held_back && Instant::now() < hang_guard {
        held_back = cassie
            .statement_resources
            .snapshot_intent
            .yielding_statements()
            == 1;
        std::thread::yield_now();
    }

    // Act
    drop(running_statement);
    let (captured, installed) = capture.join().expect("capture worker");
    let entered = new_statement.join().expect("statement worker");

    // Assert
    assert!(held_back, "the new statement yields to the waiting capture");
    assert!(captured);
    assert!(installed);
    assert!(entered);
    assert_eq!(
        cassie
            .statement_resources
            .snapshot_intent
            .yielding_statements(),
        0
    );
}

/// A statement of another session that is paused at its call of `pg_sleep`.
struct PausedStatement {
    resume: std::sync::mpsc::SyncSender<()>,
    worker: std::thread::JoinHandle<Result<(), CassieError>>,
    waits: std::sync::Arc<BackendWait>,
}

impl PausedStatement {
    fn resume(&self) {
        self.resume.send(()).expect("resume the statement");
    }

    fn finish(self) {
        let ended = self.worker.join().expect("statement thread");
        ended.expect("the statement that was paused");
    }
}

fn pause_statement(cassie: &Cassie, sql: &'static str) -> PausedStatement {
    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let cassie = cassie.clone();
    let waits = std::sync::Arc::<BackendWait>::default();
    let backend = std::sync::Arc::clone(&waits);
    let worker = std::thread::spawn(move || {
        let _backend = BackendScope::enter(backend);
        let session = cassie.create_session("running", None);
        let (_pause, entered, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        paused_tx.send((entered, resume)).expect("hand over pause");
        cassie.execute_sql(&session, sql, Vec::new()).map(drop)
    });
    let (entered, resume) = paused_rx.recv().expect("armed pause");
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the statement reaches pg_sleep");
    PausedStatement {
        resume,
        worker,
        waits,
    }
}

fn controls_with_timeout(query_timeout_ms: u64) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_timeout_ms,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

/// Refs #2918.
#[test]
fn should_open_a_repeatable_snapshot_beside_a_running_read() {
    for read_only in [true, false] {
        // Arrange
        let (cassie, session, parsed) = fixture();
        session.rollback_transaction();
        session
            .begin_transaction_with_modes(
                Some(TransactionIsolation::RepeatableRead),
                TransactionModes {
                    read_only: Some(read_only),
                    deferrable: Some(false),
                },
            )
            .expect("REPEATABLE READ");
        let running = pause_statement(&cassie, "SELECT pg_sleep(0)");

        // Act
        let captured =
            cassie.prepare_transaction_read_view(&session, &parsed, &controls_with_timeout(2_000));
        let was_running = !running.worker.is_finished();
        running.resume();

        // Assert
        captured.expect("a read holds no snapshot back");
        assert!(was_running);
        assert!(session.repeatable_read_capture_generation().is_none());
        running.finish();
    }
}

/// Refs #2918.
#[test]
fn should_keep_a_snapshot_behind_a_running_write() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let owner = cassie.create_session("owner", None);
    cassie
        .execute_sql(&owner, "CREATE TABLE beside (id INT)", Vec::new())
        .expect("create table");
    let running = pause_statement(
        &cassie,
        "INSERT INTO beside SELECT 1 WHERE pg_sleep(0)::text = ''",
    );

    // Act
    let early = cassie.prepare_transaction_read_view(&session, &parsed, &controls_with_timeout(50));
    running.resume();
    running.finish();
    let late = cassie.prepare_transaction_read_view(&session, &parsed, &controls(1 << 24));

    // Assert
    assert!(matches!(early, Err(CassieError::DeadlineExceeded)));
    late.expect("the write has ended");
}

/// Refs #2918.
#[test]
fn should_keep_a_schema_change_behind_a_running_read() {
    // Arrange
    let (cassie, _session, _parsed) = fixture();
    let owner = cassie.create_session("owner", None);
    let run = |sql: &str| cassie.execute_sql(&owner, sql, Vec::new()).map(drop);
    run("CREATE TABLE changed (id INT)").expect("create table");
    let running = pause_statement(&cassie, "SELECT pg_sleep(0)");

    // Act
    let staged = run("BEGIN").and_then(|()| run("ALTER TABLE changed ADD COLUMN n INT"));
    let early = cassie.commit_transaction_with_controls(&owner, &controls_with_timeout(50));
    running.resume();
    running.finish();
    let late = run("ALTER TABLE changed ADD COLUMN n INT");

    // Assert
    staged.expect("staging waits for nobody");
    assert_eq!(early.expect_err("the read still runs").sql_state(), "57014");
    late.expect("the read has ended, and the canceled change is undone");
}

/// The snapshot holds the catalog lock while it is taken. A sequence that a
/// `SELECT` advances waits for it, like any other change of the catalog.
/// Refs #2918.
#[test]
fn should_keep_a_sequence_advance_of_a_running_read_out_of_a_snapshot() {
    // Arrange
    let (cassie, _session, _parsed) = fixture();
    let owner = cassie.create_session("owner", None);
    cassie
        .execute_sql(&owner, "CREATE SEQUENCE drawn", Vec::new())
        .expect("create sequence");
    let running = pause_statement(
        &cassie,
        "SELECT nextval('drawn') WHERE pg_sleep(0)::text = ''",
    );
    let sequence = cassie.midge.canonical_collection_name("drawn");
    let drawn = || cassie.publication_catalog.get_sequence(&sequence);
    let before = drawn();

    // Act
    let snapshot = cassie
        .catalog_publication
        .try_write_for(Duration::from_secs(2));
    let was_free = snapshot.is_some();
    running.resume();
    let hang_guard = Instant::now() + Duration::from_secs(5);
    let waits = || running.waits.current() == Some(WaitKind::CatalogPublication);
    while was_free && !waits() && Instant::now() < hang_guard {
        std::thread::yield_now();
    }
    let waited = waits();
    let during = drawn();
    drop(snapshot);
    running.finish();

    // Assert
    assert!(was_free, "a read leaves the catalog lock to a snapshot");
    assert!(before.is_some());
    assert!(waited, "the advance waits for the snapshot");
    assert_eq!(during, before);
    assert_ne!(drawn(), before);
}

/// Refs #2918.
#[test]
fn should_read_in_another_session_while_a_snapshot_waits_for_a_write() {
    // Arrange
    let (cassie, session, parsed) = fixture();
    let owner = cassie.create_session("owner", None);
    let run = |sql: &str| cassie.execute_sql(&owner, sql, Vec::new()).map(drop);
    run("CREATE TABLE keyed (id INT PRIMARY KEY)").expect("create table");
    let running_write = cassie.catalog_publication.read();
    let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
    let capture_cassie = cassie.clone();
    let capture = std::thread::spawn(move || {
        PUBLICATION_WAIT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                waiting_tx.send(()).expect("announce capture wait");
            }));
        });
        capture_cassie.prepare_transaction_read_view(&session, &parsed, &controls(1 << 24))
    });
    waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the snapshot waits for the write");
    let canceled = QueryCancellationHandle::new();
    canceled.cancel();
    let canceled = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        canceled,
    );

    // Act
    let read = run("SELECT id FROM keyed WHERE id = 1");
    // A statement that had to yield would see that it is canceled.
    let yields = cassie
        .publication_intent
        .enter_statement(&canceled)
        .is_err();
    let was_waiting = !capture.is_finished();
    drop(running_write);

    // Assert
    read.expect("the read runs beside the waiting snapshot");
    assert!(!yields);
    assert!(was_waiting);
    capture
        .join()
        .expect("capture worker")
        .expect("the write has ended");
}

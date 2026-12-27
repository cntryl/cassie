use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::ownership::RetentionOwner;
use super::{
    alter_retention_policy, create_retention_policy, drop_retention_policy,
    enforce_retention_policy, Cassie, HashMap, QueryError,
};
use crate::catalog::{RetentionPolicyMeta, RetentionScheduleState};
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::runtime::test_sync::join_test_thread;
use crate::sql::ast::{
    AlterRetentionPolicyAction, AlterRetentionPolicyStatement, CreateRetentionPolicyStatement,
    EnforceRetentionPolicyStatement, QueryStatement, RetentionEnforcementMode,
};
use crate::sql::binder::bind_with_context;
use crate::types::Value;
use cassie_binder::BindingContext;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::StorageFamily;

const TABLE: &str = "postgres.public.retention_events";
const POLICY: &str = "postgres.public.retention_policy";
const DUE: &str = "2026-01-03T00:00:00Z";
const EXPIRED: &str = "2026-01-01T00:00:00Z";
const AT_CUTOFF: &str = "2026-01-02T00:00:00Z";
const LATER: &str = "2026-01-08T00:00:00Z";
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);
const OWNER_PAUSE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Boundary {
    CapturedOwner,
    WaitingForGate,
    FirstCollectionGateAttempted,
    BeforeBatchPublication,
}

type Hook = (Boundary, Box<dyn FnOnce()>);
type EnforcementResult = Result<QueryResult, QueryError>;

thread_local! {
    static PAUSE: RefCell<Option<Hook>> = RefCell::new(None);
}

pub(super) fn install_hook(boundary: Boundary, hook: impl FnOnce() + 'static) {
    PAUSE.with(|slot| {
        assert!(slot.borrow().is_none(), "one retention hook per worker");
        *slot.borrow_mut() = Some((boundary, Box::new(hook)));
    });
}

pub(super) fn reach(boundary: Boundary) {
    let hook = PAUSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|(phase, _)| *phase == boundary) {
            slot.take()
        } else {
            None
        }
    });
    if let Some((_, hook)) = hook {
        hook();
    }
}

pub(super) fn sql(cassie: &Cassie, statement: &str) -> QueryResult {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
}

fn create_policy(cassie: &Cassie) {
    for statement in [
        "CREATE TABLE retention_events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
        "CREATE RETENTION POLICY retention_policy ON retention_events USING event_at RETAIN FOR '1 day'",
        "ALTER RETENTION POLICY retention_policy SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
    ] {
        sql(cassie, statement);
    }
}

pub(super) fn fixture() -> Cassie {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("start Cassie");
    create_policy(&cassie);
    cassie
}

pub(super) fn seed(cassie: &Cassie, count: usize, last_event_at: &str) {
    let documents = (1..=count)
        .map(|id| {
            let at = if id == count { last_event_at } else { EXPIRED };
            (
                Some(format!("{id:04}")),
                serde_json::json!({"id": id, "event_at": at}),
            )
        })
        .collect();
    cassie
        .midge
        .put_documents(TABLE, documents)
        .expect("seed ordered storage rows");
}

pub(super) fn rows(cassie: &Cassie) -> Vec<Vec<Value>> {
    sql(cassie, "SELECT id FROM retention_events ORDER BY id")
        .rows()
        .to_vec()
}

fn stored_policy(cassie: &Cassie) -> Option<RetentionPolicyMeta> {
    cassie
        .midge
        .list_retention_policies()
        .expect("read durable retention policy")
        .into_iter()
        .find(|policy| policy.name == POLICY)
}

pub(super) fn enforce(
    cassie: &Cassie,
    mode: RetentionEnforcementMode,
    at: &str,
    controls: &QueryExecutionControls,
) -> EnforcementResult {
    enforce_retention_policy(
        cassie,
        None,
        &EnforceRetentionPolicyStatement {
            name: POLICY.into(),
            at: at.into(),
            mode,
        },
        &HashMap::new(),
        controls,
    )
}

fn due(cassie: &Cassie) -> QueryResult {
    enforce(
        cassie,
        RetentionEnforcementMode::DueAt,
        DUE,
        &cassie.runtime.query_controls(Instant::now()),
    )
    .expect("scheduled tick")
}

pub(super) fn cancellable() -> (QueryExecutionControls, QueryCancellationHandle) {
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeConfig::default().limits,
        Instant::now(),
        cancellation.clone(),
    );
    (controls, cancellation)
}

struct PausedEnforcement {
    release: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<EnforcementResult>>,
}

impl PausedEnforcement {
    fn start(
        cassie: &Cassie,
        mode: RetentionEnforcementMode,
        at: &'static str,
        boundary: Boundary,
    ) -> Self {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let cassie = cassie.clone();
        let worker = thread::spawn(move || {
            install_hook(boundary, move || {
                reached_tx.send(()).expect("signal retention boundary");
                resume
                    .recv_timeout(OWNER_PAUSE_TIMEOUT)
                    .expect("release retention boundary");
            });
            enforce(
                &cassie,
                mode,
                at,
                &cassie.runtime.query_controls(Instant::now()),
            )
        });
        let paused = Self {
            release: Some(release),
            worker: Some(worker),
        };
        reached_rx
            .recv_timeout(HANDOFF_TIMEOUT)
            .expect("reach retention boundary");
        paused
    }

    fn finish(mut self) -> EnforcementResult {
        self.release
            .take()
            .expect("paused retention")
            .send(())
            .expect("resume retention");
        join_test_thread(
            self.worker.take().expect("retention worker"),
            "retention enforcement",
        )
    }
}

impl Drop for PausedEnforcement {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

fn tick_during_control(
    cassie: &Cassie,
    control: impl FnOnce(&Cassie, &QueryExecutionControls) -> EnforcementResult + Send + 'static,
) -> QueryResult {
    let tick = PausedEnforcement::start(
        cassie,
        RetentionEnforcementMode::DueAt,
        DUE,
        Boundary::BeforeBatchPublication,
    );
    let (progress_tx, progress_rx) = mpsc::channel();
    let worker = {
        let cassie = cassie.clone();
        thread::spawn(move || {
            let gate_tx = progress_tx.clone();
            install_hook(Boundary::WaitingForGate, move || {
                gate_tx.send(()).expect("control reached gate wait");
            });
            let result = control(&cassie, &cassie.runtime.query_controls(Instant::now()));
            let _ = progress_tx.send(());
            result
        })
    };
    // The old path completes the mutation here. The gated path reaches its
    // gate wait while the tick still owns the gate.
    progress_rx
        .recv_timeout(HANDOFF_TIMEOUT)
        .expect("control reached the tick boundary");
    let tick = tick.finish().expect("finish tick");
    let _ = join_test_thread(worker, "retention control").expect("control succeeds");
    tick
}

#[test]
fn should_keep_a_policy_suspended_after_an_in_flight_tick() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 1, EXPIRED);

    // Act
    let tick = tick_during_control(&cassie, |cassie, controls| {
        alter_retention_policy(
            cassie,
            None,
            &AlterRetentionPolicyStatement {
                name: POLICY.into(),
                action: AlterRetentionPolicyAction::Suspend,
            },
            controls,
        )
    });
    let durable = stored_policy(&cassie).expect("durable suspended policy");

    // Assert
    assert_eq!(tick.command(), "ENFORCE RETENTION 1");
    assert_eq!(durable.schedule_state, RetentionScheduleState::Suspended);
    assert_eq!(durable.last_deleted_rows, 1);
    assert_eq!(cassie.catalog.get_retention_policy(POLICY), Some(durable));
}

#[test]
fn should_keep_a_policy_dropped_after_an_in_flight_tick() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 1, EXPIRED);

    // Act
    let tick = tick_during_control(&cassie, |cassie, controls| {
        drop_retention_policy(cassie, POLICY, false, controls)
    });

    // Assert
    assert_eq!(tick.command(), "ENFORCE RETENTION 1");
    assert_eq!(stored_policy(&cassie), None);
    assert_eq!(cassie.catalog.get_retention_policy(POLICY), None);
}

#[test]
fn should_reject_a_prebound_retention_create_for_an_existing_policy() {
    // Arrange
    let request = CreateRetentionPolicyStatement {
        name: POLICY.into(),
        collection: TABLE.into(),
        timestamp_field: "event_at".into(),
        retention_duration: "2 days".into(),
        if_not_exists: false,
    };
    let cassie = fixture();
    let before = stored_policy(&cassie).expect("active policy");

    // Act
    let stale = create_retention_policy(
        &cassie,
        None,
        &request,
        &cassie.runtime.query_controls(Instant::now()),
    );

    // Assert
    assert!(
        stale.is_err(),
        "stale CREATE overwrote the policy: {stale:?}"
    );
    assert_eq!(stored_policy(&cassie), Some(before));
}

#[test]
fn should_allow_prebound_retention_create_if_not_exists_without_a_target() {
    // Arrange
    let cassie = fixture();
    let before = stored_policy(&cassie).expect("active policy");
    let request = CreateRetentionPolicyStatement {
        name: POLICY.into(),
        collection: "unbound_missing_target".into(),
        timestamp_field: "event_at".into(),
        retention_duration: "2 days".into(),
        if_not_exists: true,
    };

    // Act
    let duplicate = create_retention_policy(
        &cassie,
        None,
        &request,
        &cassie.runtime.query_controls(Instant::now()),
    )
    .expect("IF NOT EXISTS ignores the unused target");

    // Assert
    assert_eq!(duplicate.command(), "CREATE RETENTION POLICY");
    assert_eq!(stored_policy(&cassie), Some(before));
}

#[test]
fn should_keep_a_bound_retention_create_no_op_after_drop() {
    // Arrange
    let cassie = fixture();
    let parsed = crate::sql::parse_statement(
        "CREATE RETENTION POLICY IF NOT EXISTS retention_policy
         ON other.public.retention_events USING event_at RETAIN FOR '2 days'",
    )
    .expect("parse a cross-database target");
    let context = BindingContext::scoped("postgres".to_owned(), vec!["public".to_owned()]);
    let bound = bind_with_context(parsed.clone(), &cassie.catalog, &context)
        .expect("an extant policy skips target binding");
    let QueryStatement::CreateRetentionPolicy(request) = bound.statement.statement else {
        panic!("expected a bound retention CREATE");
    };

    // Act
    sql(&cassie, "DROP RETENTION POLICY retention_policy");
    let fresh = bind_with_context(parsed, &cassie.catalog, &context);
    let result = create_retention_policy(
        &cassie,
        None,
        &request,
        &cassie.runtime.query_controls(Instant::now()),
    )
    .expect("execute the original no-op");

    // Assert
    assert!(matches!(fresh, Err(CassieError::Unsupported(message))
        if message.contains("cross-database relation references")));
    assert_eq!(result.command(), "CREATE RETENTION POLICY");
    assert_eq!(stored_policy(&cassie), None);
    assert_eq!(cassie.catalog.get_retention_policy(POLICY), None);
}

#[test]
fn should_hold_the_canonical_gate_for_an_unscoped_retention_owner() {
    // Arrange
    const LOGICAL: &str = "z_events";
    const PHYSICAL: &str = "postgres.public.z_events";
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    sql(&cassie, "CREATE TABLE z_events (event_at TIMESTAMP)");
    let schema = cassie.catalog.get_schema(LOGICAL).expect("unscoped table");
    let controls = cassie.runtime.query_controls(Instant::now());
    let owner = RetentionOwner::for_collection(&cassie, POLICY.into(), LOGICAL.into(), &controls)
        .expect("physical retention owner");
    let logical = cassie.midge.collection_write_gate(LOGICAL);
    let physical = cassie.midge.collection_write_gate(PHYSICAL);
    let (attempted_tx, attempted_rx) = mpsc::channel();

    // Act
    let (physical_available_while_logical_held, inside) = thread::scope(|scope| {
        let logical_guard = logical.lock();
        let worker = {
            let cassie = &cassie;
            let (logical, physical) = (Arc::clone(&logical), Arc::clone(&physical));
            scope.spawn(move || {
                install_hook(Boundary::FirstCollectionGateAttempted, move || {
                    attempted_tx
                        .send(())
                        .expect("signal first collection gate attempt");
                });
                owner
                    .with_gates(cassie, &controls, || {
                        Ok(thread::scope(|scope| {
                            scope
                                .spawn(|| {
                                    (logical.try_lock().is_none(), physical.try_lock().is_none())
                                })
                                .join()
                                .expect("inspect collection guards from another thread")
                        }))
                    })
                    .expect("open retention gates")
            })
        };
        attempted_rx
            .recv_timeout(HANDOFF_TIMEOUT)
            .expect("reach first collection gate attempt");
        let physical_available = physical.try_lock().is_some();
        drop(logical_guard);
        (
            physical_available,
            worker.join().expect("retention owner completes"),
        )
    });

    // Assert
    assert_eq!(schema.collection, LOGICAL);
    assert!(physical_available_while_logical_held);
    assert_eq!(inside, (true, true));
}

#[test]
fn should_reject_an_enforcement_target_replaced_before_the_gate() {
    // Arrange
    let cassie = fixture();
    let old_identity = cassie
        .midge
        .current_row_schema_identity(TABLE)
        .expect("old identity read");

    // Act
    let stale = PausedEnforcement::start(
        &cassie,
        RetentionEnforcementMode::DueAt,
        DUE,
        Boundary::CapturedOwner,
    );
    for statement in [
        "DROP RETENTION POLICY retention_policy",
        "DROP TABLE retention_events",
    ] {
        sql(&cassie, statement);
    }
    create_policy(&cassie);
    seed(&cassie, 1, EXPIRED);
    let policy_before = stored_policy(&cassie).expect("replacement policy");
    let new_identity = cassie
        .midge
        .current_row_schema_identity(TABLE)
        .expect("new identity read");
    let result = stale.finish();

    // Assert
    assert!(old_identity.is_some());
    assert!(new_identity.is_some());
    assert_ne!(old_identity, new_identity);
    assert!(
        result.is_err(),
        "old invocation affected replacement: {result:?}"
    );
    assert_eq!(rows(&cassie), vec![vec![Value::Int64(1)]]);
    assert_eq!(stored_policy(&cassie), Some(policy_before));
}

#[test]
fn should_cancel_a_gate_wait_before_the_scheduled_owner_releases() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 1, EXPIRED);
    let owner = PausedEnforcement::start(
        &cassie,
        RetentionEnforcementMode::DueAt,
        DUE,
        Boundary::BeforeBatchPublication,
    );
    let (controls, cancellation) = cancellable();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();

    // Act
    let waiter = {
        let cassie = cassie.clone();
        thread::spawn(move || {
            install_hook(Boundary::WaitingForGate, move || {
                entered_tx.send(()).expect("waiter reached the gate wait");
            });
            let result = enforce(&cassie, RetentionEnforcementMode::DueAt, DUE, &controls);
            let _ = finished_tx.send(result);
        })
    };
    entered_rx
        .recv_timeout(HANDOFF_TIMEOUT)
        .expect("waiter reaches the owning gate");
    cancellation.cancel();
    let while_owned = finished_rx.recv_timeout(HANDOFF_TIMEOUT);
    let owner_result = owner.finish().expect("owner completes normally");
    let () = join_test_thread(waiter, "canceled retention waiter");

    // Assert
    assert!(
        matches!(
            while_owned,
            Ok(Err(QueryError::Cassie(CassieError::QueryCanceled)))
        ),
        "expected cancellation before owner release, received {while_owned:?}"
    );
    assert_eq!(owner_result.command(), "ENFORCE RETENTION 1");
    let durable = stored_policy(&cassie).expect("owner progress");
    assert_eq!(durable.last_failure, None);
}

#[test]
fn should_replay_a_pending_window_started_while_at_waits() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 257, AT_CUTOFF);

    // Act
    let explicit = PausedEnforcement::start(
        &cassie,
        RetentionEnforcementMode::At,
        LATER,
        Boundary::CapturedOwner,
    );
    let first = due(&cassie);
    let pending = stored_policy(&cassie).expect("first batch metadata");
    let replay = explicit.finish().expect("replay old cutoff");
    let completed = stored_policy(&cassie).expect("replay metadata");

    // Assert
    assert_eq!(first.command(), "ENFORCE RETENTION 256");
    assert!(pending.pending_cutoff_us.is_some());
    assert_eq!(replay.command(), "ENFORCE RETENTION 0");
    assert_eq!(rows(&cassie), vec![vec![Value::Int64(257)]]);
    assert_eq!(
        completed.last_successful_cutoff_us,
        pending.pending_cutoff_us
    );
    assert_eq!(completed.pending_cutoff_us, None);
}

#[test]
fn should_apply_a_one_off_cutoff_when_the_pending_window_finishes_before_at() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 257, AT_CUTOFF);
    let first = due(&cassie);

    // Act
    let explicit = PausedEnforcement::start(
        &cassie,
        RetentionEnforcementMode::At,
        LATER,
        Boundary::CapturedOwner,
    );
    let completion = due(&cassie);
    let one_off = explicit.finish().expect("apply requested cutoff");

    // Assert
    assert_eq!(first.command(), "ENFORCE RETENTION 256");
    assert_eq!(completion.command(), "ENFORCE RETENTION 0");
    assert_eq!(one_off.command(), "ENFORCE RETENTION 1");
    assert_eq!(rows(&cassie), Vec::<Vec<Value>>::new());
}

struct LocalDirectory(PathBuf);

impl Drop for LocalDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_local(path: &Path) -> Cassie {
    let cassie = Cassie::new_local_with_data_dir_and_config(path, CassieRuntimeConfig::default())
        .expect("local retention fixture");
    cassie.startup().expect("start local fixture");
    cassie
}

fn cursor(metadata: &RetentionPolicyMeta) -> (Option<i64>, Option<&str>, u64, u64, u64) {
    (
        metadata.pending_cutoff_us,
        metadata.pending_last_row_id.as_deref(),
        metadata.pending_scanned_rows,
        metadata.pending_deleted_rows,
        metadata.pending_skipped_rows,
    )
}

#[test]
fn should_reopen_a_policy_at_its_cursor_after_a_failed_batch() {
    // Arrange
    let directory = LocalDirectory(
        std::env::temp_dir().join(format!("cassie-retention-owner-{}", uuid::Uuid::new_v4())),
    );
    let cassie = open_local(&directory.0);
    create_policy(&cassie);
    seed(&cassie, 257, EXPIRED);
    let first = due(&cassie);
    let before = stored_policy(&cassie).expect("first batch progress");
    let (controls, cancellation) = cancellable();

    // Act
    install_hook(Boundary::BeforeBatchPublication, move || {
        cancellation.cancel();
    });
    let failed = enforce(&cassie, RetentionEnforcementMode::DueAt, DUE, &controls);
    let after = stored_policy(&cassie).expect("durable progress after cancellation");
    let live = cassie
        .catalog
        .get_retention_policy(POLICY)
        .expect("live progress");
    let after_rows = rows(&cassie);
    cassie.shutdown();
    drop(cassie);
    let reopened = open_local(&directory.0);
    let recovered = reopened
        .catalog
        .get_retention_policy(POLICY)
        .expect("hydrated cursor");
    let recovered_rows = rows(&reopened);
    let resumed = due(&reopened);
    let completed = stored_policy(&reopened).expect("resumed policy");

    // Assert
    assert_eq!(first.command(), "ENFORCE RETENTION 256");
    assert!(matches!(
        failed,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
    assert!(before.pending_cutoff_us.is_some());
    assert_eq!(
        cursor(&before),
        (before.pending_cutoff_us, Some("0256"), 256, 256, 0)
    );
    assert_eq!(cursor(&after), cursor(&before));
    assert_eq!(cursor(&live), cursor(&before));
    assert_eq!(cursor(&recovered), cursor(&before));
    assert_eq!(after_rows, vec![vec![Value::Int64(257)]]);
    assert_eq!(recovered_rows, after_rows);
    assert_eq!(resumed.command(), "ENFORCE RETENTION 1");
    assert_eq!(completed.last_deleted_rows, 257);
    assert_eq!(
        completed.last_successful_cutoff_us,
        before.pending_cutoff_us
    );
    assert_eq!(completed.pending_cutoff_us, None);
}

const DURATION_WINDOW: &str =
    "ENFORCE RETENTION POLICY retention_policy DUE AT '2026-02-01T00:00:00Z'";
const CHANGE_DURATION: &str = "ALTER RETENTION POLICY retention_policy RETAIN FOR '7 days'";

fn open_duration_fixture() -> (LocalDirectory, Cassie) {
    let directory = LocalDirectory(std::env::temp_dir().join(format!(
        "cassie-retention-duration-{}",
        uuid::Uuid::new_v4()
    )));
    let cassie = open_local(&directory.0);
    for statement in [
        "CREATE TABLE retention_events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
        "CREATE RETENTION POLICY retention_policy ON retention_events USING event_at RETAIN FOR '30 days'",
        "ALTER RETENTION POLICY retention_policy SCHEDULE DAILY START AT '2026-02-01T00:00:00Z'",
    ] {
        sql(&cassie, statement);
    }
    (directory, cassie)
}

fn seed_duration_fixture(cassie: &Cassie, count: u64) {
    let documents = (1..=count)
        .map(|id| {
            // Only expired rows consume the page. The final row survives the
            // original 30-day window but expires under the new 7-day policy.
            let at = if id == count {
                "2026-01-24T00:00:00Z"
            } else {
                EXPIRED
            };
            (
                Some(format!("{id:04}")),
                serde_json::json!({"id": id, "event_at": at}),
            )
        })
        .collect();
    cassie
        .midge
        .put_documents(TABLE, documents)
        .expect("seed ordered retention rows");
}

fn reopen_duration_fixture(cassie: Cassie, directory: &LocalDirectory) -> Cassie {
    cassie.shutdown();
    drop(cassie);
    open_local(&directory.0)
}

fn write_legacy_pending_policy(cassie: &Cassie, policy: &RetentionPolicyMeta) {
    let (_, key, value) = cassie
        .midge
        .retention_policy_data_write(policy)
        .expect("durable retention record");
    let mut record: serde_json::Value = serde_json::from_slice(&value).expect("retention JSON");
    record
        .as_object_mut()
        .expect("retention record object")
        .remove("pending_retention_duration");
    let legacy = serde_json::to_vec(&record).expect("pre-upgrade retention JSON");
    cassie
        .midge
        .raw_put(StorageFamily::Data, &key, &legacy)
        .expect("persist legacy pending policy");
}

#[test]
fn should_keep_the_open_duration_for_due_batches_after_reopen() {
    // Arrange
    let (directory, cassie) = open_duration_fixture();
    seed_duration_fixture(&cassie, 257);
    let first = sql(&cassie, DURATION_WINDOW);
    let pending = stored_policy(&cassie).expect("first batch progress");

    // Act
    sql(&cassie, CHANGE_DURATION);
    let reopened = reopen_duration_fixture(cassie, &directory);
    let recovered = reopened
        .catalog
        .get_retention_policy(POLICY)
        .expect("hydrated pending window");
    let resumed = sql(&reopened, DURATION_WINDOW);
    let completed = stored_policy(&reopened).expect("original window completion");
    let before_next_window = rows(&reopened);
    let next = sql(
        &reopened,
        "ENFORCE RETENTION POLICY retention_policy DUE AT '2026-02-02T00:00:00Z'",
    );

    // Assert
    assert_eq!(first.command(), "ENFORCE RETENTION 256");
    assert!(pending.pending_cutoff_us.is_some());
    assert_eq!(
        cursor(&pending),
        (pending.pending_cutoff_us, Some("0256"), 256, 256, 0)
    );
    assert_eq!(cursor(&recovered), cursor(&pending));
    assert_eq!(recovered.retention_duration, "7 days");
    assert_eq!(resumed.command(), "ENFORCE RETENTION 0");
    assert_eq!(completed.last_deleted_rows, 256);
    assert_eq!(
        completed.last_successful_cutoff_us,
        pending.pending_cutoff_us
    );
    assert_eq!(completed.pending_cutoff_us, None);
    assert_eq!(before_next_window, vec![vec![Value::Int64(257)]]);
    assert_eq!(next.command(), "ENFORCE RETENTION 1");
    assert_eq!(rows(&reopened), Vec::<Vec<Value>>::new());
}

#[test]
fn should_capture_a_legacy_pending_duration_before_alter() {
    // Arrange
    let (directory, cassie) = open_duration_fixture();
    seed_duration_fixture(&cassie, 257);
    let first = sql(&cassie, DURATION_WINDOW);
    let pending = stored_policy(&cassie).expect("first batch progress");
    write_legacy_pending_policy(&cassie, &pending);
    let legacy = reopen_duration_fixture(cassie, &directory);

    // Act
    sql(&legacy, CHANGE_DURATION);
    let reopened = reopen_duration_fixture(legacy, &directory);
    let recovered = stored_policy(&reopened).expect("altered pending policy");
    let replay = sql(
        &reopened,
        "ENFORCE RETENTION POLICY retention_policy AT '2026-02-02T00:00:00Z'",
    );
    let completed = stored_policy(&reopened).expect("original window completion");

    // Assert
    assert_eq!(first.command(), "ENFORCE RETENTION 256");
    assert!(pending.pending_cutoff_us.is_some());
    assert_eq!(cursor(&recovered), cursor(&pending));
    assert_eq!(recovered.retention_duration, "7 days");
    assert_eq!(replay.command(), "ENFORCE RETENTION 0");
    assert_eq!(completed.last_deleted_rows, 256);
    assert_eq!(
        completed.last_successful_cutoff_us,
        pending.pending_cutoff_us
    );
    assert_eq!(completed.pending_cutoff_us, None);
    assert_eq!(rows(&reopened), vec![vec![Value::Int64(257)]]);
}

#[test]
fn should_resume_a_legacy_window_after_correcting_its_unusable_duration() {
    // Arrange
    let (directory, cassie) = open_duration_fixture();
    seed_duration_fixture(&cassie, 257);
    sql(&cassie, DURATION_WINDOW);
    let mut pending = stored_policy(&cassie).expect("first batch progress");
    pending.retention_duration = format!("{} days", u64::MAX);
    write_legacy_pending_policy(&cassie, &pending);
    let legacy = reopen_duration_fixture(cassie, &directory);
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());

    // Act
    let failed = enforce(&legacy, RetentionEnforcementMode::At, DUE, &controls);
    let after_failure = stored_policy(&legacy).expect("failed replay progress");
    let rows_after_failure = rows(&legacy);
    sql(
        &legacy,
        "ALTER RETENTION POLICY retention_policy RETAIN FOR '30 days'",
    );
    sql(&legacy, CHANGE_DURATION);
    let reopened = reopen_duration_fixture(legacy, &directory);
    let recovered = stored_policy(&reopened).expect("corrected pending policy");
    let replay = enforce(
        &reopened,
        RetentionEnforcementMode::At,
        "2026-03-02T00:00:00Z",
        &controls,
    );
    let completed = stored_policy(&reopened).expect("original window completion");

    // Assert
    assert!(matches!(failed, Err(QueryError::General(_))));
    assert_eq!(cursor(&after_failure), cursor(&pending));
    assert_eq!(after_failure.pending_retention_duration, None);
    assert!(after_failure.last_failure.is_some());
    assert_eq!(rows_after_failure, vec![vec![Value::Int64(257)]]);
    assert_eq!(cursor(&recovered), cursor(&pending));
    assert_eq!(
        recovered.pending_retention_duration.as_deref(),
        Some("30 days")
    );
    assert_eq!(recovered.retention_duration, "7 days");
    assert_eq!(recovered.last_failure, after_failure.last_failure);
    assert_eq!(
        replay.expect("corrected replay succeeds").command(),
        "ENFORCE RETENTION 0"
    );
    assert_eq!(
        completed.last_successful_cutoff_us,
        pending.pending_cutoff_us
    );
    assert_eq!(completed.pending_cutoff_us, None);
    assert_eq!(rows(&reopened), rows_after_failure);
}

#[test]
fn should_reject_retention_duration_unit_overflow() {
    // Arrange
    let duration = format!("{} hours", i64::MAX);

    // Act
    let parsed = cassie_maintenance::retention::window::parse_duration(&duration)
        .map_err(QueryError::General);

    // Assert
    assert!(matches!(parsed, Err(QueryError::General(_))));
}

#[test]
fn should_preserve_the_pending_cursor_when_its_saved_duration_cannot_be_subtracted() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 1, EXPIRED);
    let mut pending = stored_policy(&cassie).expect("scheduled policy");
    let cutoff = time::Date::MIN.midnight().assume_utc();
    pending.pending_cutoff_us = Some(super::timestamp_micros(cutoff).expect("stored cutoff"));
    pending.pending_retention_duration = Some("1 day".into());
    pending.pending_last_row_id = Some("0000".into());
    pending.pending_scanned_rows = 1;
    cassie
        .midge
        .put_retention_policy(&pending)
        .expect("persist pending policy");
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());

    // Act
    let rejected = enforce(&cassie, RetentionEnforcementMode::At, DUE, &controls);
    let after = stored_policy(&cassie).expect("pending policy after failed replay");

    // Assert
    assert!(matches!(rejected, Err(QueryError::General(_))));
    assert_eq!(cursor(&after), cursor(&pending));
    assert_eq!(
        after.pending_retention_duration,
        pending.pending_retention_duration
    );
    assert!(after.last_failure.is_some());
    assert_eq!(rows(&cassie), vec![vec![Value::Int64(1)]]);
}

#[test]
fn should_keep_the_duration_of_a_window_opened_by_a_failed_first_batch() {
    // Arrange
    let (directory, cassie) = open_duration_fixture();
    seed_duration_fixture(&cassie, 1);
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );

    // Act
    let failed = enforce(
        &cassie,
        RetentionEnforcementMode::DueAt,
        "2026-02-01T00:00:00Z",
        &controls,
    );
    let pending = stored_policy(&cassie).expect("failed first batch progress");
    sql(&cassie, CHANGE_DURATION);
    let reopened = reopen_duration_fixture(cassie, &directory);
    let resumed = sql(&reopened, DURATION_WINDOW);
    let completed = stored_policy(&reopened).expect("resumed policy");

    // Assert
    assert!(matches!(
        failed,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert!(pending.pending_cutoff_us.is_some());
    assert_eq!(cursor(&pending), (pending.pending_cutoff_us, None, 0, 0, 0));
    assert!(pending.last_failure.is_some());
    assert_eq!(resumed.command(), "ENFORCE RETENTION 0");
    assert_eq!(completed.last_failure, pending.last_failure);
    assert_eq!(
        completed.last_successful_cutoff_us,
        pending.pending_cutoff_us
    );
    assert_eq!(rows(&reopened), vec![vec![Value::Int64(1)]]);
}

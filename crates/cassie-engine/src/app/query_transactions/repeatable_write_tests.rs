//! Known failed publications do not retarget an RR conflict intent.

use super::*;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

#[path = "row_wait_publication_tests.rs"]
mod row_wait_publication_tests;

pub(super) struct RowWaitWorkerGuard<T> {
    cassie: Cassie,
    owner: CassieSession,
    worker: Option<std::thread::JoinHandle<T>>,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    armed: bool,
}

impl<T> RowWaitWorkerGuard<T> {
    pub(super) fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
    }

    pub(super) fn join(mut self) -> std::thread::Result<T> {
        let worker = self.worker.take().expect("row wait worker still armed");
        match worker.join() {
            Ok(result) => {
                self.armed = false;
                Ok(result)
            }
            Err(error) => Err(error),
        }
    }
}

impl<T> Drop for RowWaitWorkerGuard<T> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(cancellation) = &self.cancellation {
            cancellation.cancel();
        }
        let _ = self.cassie.execute_sql(&self.owner, "ROLLBACK", Vec::new());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) fn wait_for_row_or_cleanup<T: Send + 'static>(
    wait_reached_rx: &std::sync::mpsc::Receiver<()>,
    cassie: &Cassie,
    owner: &CassieSession,
    worker: std::thread::JoinHandle<T>,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) -> RowWaitWorkerGuard<T> {
    let guard = arm_row_wait_worker(cassie, owner, worker, cancellation);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match wait_reached_rx.recv_timeout(remaining) {
            // The observer is process-wide. Only this fixture's wait authorizes release.
            Ok(()) if cassie.transaction_unique_waits.waiting_count() != 0 => return guard,
            Ok(()) if !remaining.is_zero() => {}
            result => panic!("row wait boundary was not reached: {result:?}"),
        }
    }
}

fn arm_row_wait_worker<T: Send + 'static>(
    cassie: &Cassie,
    owner: &CassieSession,
    worker: std::thread::JoinHandle<T>,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) -> RowWaitWorkerGuard<T> {
    RowWaitWorkerGuard {
        cassie: cassie.clone(),
        owner: owner.clone(),
        worker: Some(worker),
        cancellation: cancellation.cloned(),
        armed: true,
    }
}

#[test]
fn should_wait_for_a_committing_read_committed_row_owner_before_reapplying() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie
        .execute_sql(
            &setup,
            "CREATE TABLE read_committed_wait (id INT PRIMARY KEY, a INT, b INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &setup,
            "INSERT INTO read_committed_wait VALUES (1, 0, 0)",
            Vec::new(),
        )
        .expect("seed row");
    let first = cassie.create_session("first", None);
    let second = cassie.create_session("second", None);
    for session in [&first, &second] {
        cassie
            .execute_sql(session, "BEGIN", Vec::new())
            .expect("begin READ COMMITTED transaction");
    }
    cassie
        .execute_sql(
            &first,
            "UPDATE read_committed_wait SET a = 10 WHERE id = 1",
            Vec::new(),
        )
        .expect("first update owns row");
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        worker_cassie
            .execute_sql(
                &second,
                "UPDATE read_committed_wait SET b = 20 WHERE id = 1",
                Vec::new(),
            )
            .expect("second update after owner commit");
        worker_cassie
            .execute_sql(&second, "COMMIT", Vec::new())
            .expect("second commit");
    });
    let worker = wait_for_row_or_cleanup(&wait_reached_rx, &cassie, &first, worker, None);

    // Assert
    assert!(
        !worker.is_finished(),
        "waiter completed before owner commit"
    );
    cassie
        .execute_sql(&first, "COMMIT", Vec::new())
        .expect("first commit releases row owner");
    worker.join().expect("second update worker");
    let result = cassie
        .execute_sql(
            &setup,
            "SELECT id, a, b FROM read_committed_wait",
            Vec::new(),
        )
        .expect("final row");
    assert_eq!(
        result.rows(),
        &[vec![Value::Int64(1), Value::Int64(10), Value::Int64(20)]]
    );
}

#[test]
fn should_preserve_concurrent_read_committed_column_updates() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie
        .execute_sql(
            &setup,
            "CREATE TABLE read_committed_lost_update (id INT PRIMARY KEY, a INT, b INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &setup,
            "INSERT INTO read_committed_lost_update VALUES (1, 0, 0)",
            Vec::new(),
        )
        .expect("seed row");
    let first = cassie.create_session("first", None);
    let second = cassie.create_session("second", None);
    for session in [&first, &second] {
        cassie
            .execute_sql(session, "BEGIN", Vec::new())
            .expect("begin READ COMMITTED transaction");
    }
    cassie
        .execute_sql(
            &first,
            "UPDATE read_committed_lost_update SET a = 10 WHERE id = 1",
            Vec::new(),
        )
        .expect("stage first update");
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        worker_cassie
            .execute_sql(
                &second,
                "UPDATE read_committed_lost_update SET b = 20 WHERE id = 1",
                Vec::new(),
            )
            .expect("second update after owner commit");
        worker_cassie
            .execute_sql(&second, "COMMIT", Vec::new())
            .expect("second commit");
    });
    let worker = wait_for_row_or_cleanup(&wait_reached_rx, &cassie, &first, worker, None);
    assert!(
        !worker.is_finished(),
        "waiter completed before owner commit"
    );
    cassie
        .execute_sql(&first, "COMMIT", Vec::new())
        .expect("first commit");
    worker.join().expect("second update worker");
    let result = cassie
        .execute_sql(
            &setup,
            "SELECT id, a, b FROM read_committed_lost_update",
            Vec::new(),
        )
        .expect("read committed row");

    // Assert
    assert_eq!(
        result.rows(),
        &[vec![Value::Int64(1), Value::Int64(10), Value::Int64(20)]]
    );
}

#[test]
fn should_apply_overlapping_read_committed_increments_twice() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie
        .execute_sql(
            &setup,
            "CREATE TABLE read_committed_increment (id INT PRIMARY KEY, a INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &setup,
            "INSERT INTO read_committed_increment VALUES (1, 0)",
            Vec::new(),
        )
        .expect("seed row");
    let first = cassie.create_session("first", None);
    let second = cassie.create_session("second", None);
    for session in [&first, &second] {
        cassie
            .execute_sql(session, "BEGIN", Vec::new())
            .expect("begin READ COMMITTED transaction");
    }
    cassie
        .execute_sql(
            &first,
            "UPDATE read_committed_increment SET a = a + 1 WHERE id = 1",
            Vec::new(),
        )
        .expect("stage first increment");
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        worker_cassie
            .execute_sql(
                &second,
                "UPDATE read_committed_increment SET a = a + 1 WHERE id = 1",
                Vec::new(),
            )
            .expect("second increment after owner commit");
        worker_cassie
            .execute_sql(&second, "COMMIT", Vec::new())
            .expect("second commit");
    });
    let worker = wait_for_row_or_cleanup(&wait_reached_rx, &cassie, &first, worker, None);
    assert!(
        !worker.is_finished(),
        "waiter completed before owner commit"
    );
    cassie
        .execute_sql(&first, "COMMIT", Vec::new())
        .expect("first commit");
    worker.join().expect("second increment worker");
    let result = cassie
        .execute_sql(&setup, "SELECT a FROM read_committed_increment", Vec::new())
        .expect("read increment");

    // Assert
    assert_eq!(result.rows(), &[vec![Value::Int64(2)]]);
}

#[test]
fn should_keep_repeatable_read_serialization_failure_for_row_contention() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie
        .execute_sql(
            &setup,
            "CREATE TABLE rr_row_guard (id INT PRIMARY KEY, a INT, b INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &setup,
            "INSERT INTO rr_row_guard VALUES (1, 0, 0)",
            Vec::new(),
        )
        .expect("seed row");
    let first = cassie.create_session("first", None);
    let second = cassie.create_session("second", None);
    cassie
        .execute_sql(&first, "BEGIN ISOLATION LEVEL REPEATABLE READ", Vec::new())
        .expect("first begin");
    cassie
        .execute_sql(&second, "BEGIN ISOLATION LEVEL REPEATABLE READ", Vec::new())
        .expect("second begin");
    cassie
        .execute_sql(
            &first,
            "UPDATE rr_row_guard SET a = 10 WHERE id = 1",
            Vec::new(),
        )
        .expect("first update");
    let (updated, updated_rx) = std::sync::mpsc::channel();
    let (allow_commit, allow_commit_rx) = std::sync::mpsc::channel();
    let worker_cassie = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        let update = worker_cassie.execute_sql(
            &second,
            "UPDATE rr_row_guard SET b = 20 WHERE id = 1",
            Vec::new(),
        );
        updated.send(update.is_ok()).expect("report update");
        if allow_commit_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .is_err()
        {
            return Err(CassieError::Execution(
                "second commit was not released".to_owned(),
            ));
        }
        worker_cassie.execute_sql(&second, "COMMIT", Vec::new())
    });
    let worker = match updated_rx.recv_timeout(std::time::Duration::from_secs(1)) {
        Ok(updated) => {
            let guard = arm_row_wait_worker(&cassie, &first, worker, None);
            if !updated {
                drop(guard);
                panic!("second update should stage before first commit");
            }
            guard
        }
        Err(error) => {
            let guard = arm_row_wait_worker(&cassie, &first, worker, None);
            drop(guard);
            panic!("second update did not report: {error}");
        }
    };
    cassie
        .execute_sql(&first, "COMMIT", Vec::new())
        .expect("first commit");
    allow_commit.send(()).expect("release second commit");
    let second_commit = worker.join().expect("second worker");

    // Assert
    assert_eq!(
        second_commit
            .expect_err("stale RR commit")
            .descriptor()
            .sql_state,
        "40001"
    );
}

#[test]
fn should_preserve_autocommit_update_serialization() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let session = cassie.create_session("autocommit", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE autocommit_row_guard (id INT PRIMARY KEY, a INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO autocommit_row_guard VALUES (1, 0)",
            Vec::new(),
        )
        .expect("seed row");

    // Act
    cassie
        .execute_sql(
            &session,
            "UPDATE autocommit_row_guard SET a = a + 1 WHERE id = 1",
            Vec::new(),
        )
        .expect("first autocommit update");
    cassie
        .execute_sql(
            &session,
            "UPDATE autocommit_row_guard SET a = a + 1 WHERE id = 1",
            Vec::new(),
        )
        .expect("second autocommit update");
    let result = cassie
        .execute_sql(&session, "SELECT a FROM autocommit_row_guard", Vec::new())
        .expect("read row");

    // Assert
    assert_eq!(result.rows(), &[vec![Value::Int64(2)]]);
}

#[test]
fn should_cancel_a_read_committed_row_wait_with_57014() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie
        .execute_sql(
            &setup,
            "CREATE TABLE canceled_row_wait (id INT PRIMARY KEY, a INT, b INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &setup,
            "INSERT INTO canceled_row_wait VALUES (1, 0, 0)",
            Vec::new(),
        )
        .expect("seed row");
    let first = cassie.create_session("first", None);
    let second = cassie.create_session("second", None);
    for session in [&first, &second] {
        cassie
            .execute_sql(session, "BEGIN", Vec::new())
            .expect("begin");
    }
    cassie
        .execute_sql(
            &first,
            "UPDATE canceled_row_wait SET a = 10 WHERE id = 1",
            Vec::new(),
        )
        .expect("first update");
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let worker_cassie = cassie.clone();
    let worker_cancellation = cancellation.clone();
    let worker_second = second.clone();

    // Act
    let worker = std::thread::spawn(move || {
        worker_cassie.execute_sql_with_cancellation_converted(
            &worker_second,
            "UPDATE canceled_row_wait SET b = 20 WHERE id = 1",
            Vec::new(),
            &worker_cancellation,
            |_, _| Ok(()),
        )
    });
    let worker = wait_for_row_or_cleanup(
        &wait_reached_rx,
        &cassie,
        &first,
        worker,
        Some(&cancellation),
    );
    cancellation.cancel();
    let result = worker.join().expect("canceled worker");

    // Assert
    assert_eq!(
        result
            .expect_err("canceled row wait")
            .descriptor()
            .sql_state,
        "57014"
    );
    cassie
        .execute_sql(&first, "ROLLBACK", Vec::new())
        .expect("release first owner");
    cassie
        .execute_sql(&second, "ROLLBACK", Vec::new())
        .expect("release canceled transaction");
}

#[test]
fn should_wait_for_a_row_owner_before_nested_modifying_cte_reapplies() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let setup = cassie.create_session("setup", None);
    cassie
        .execute_sql(
            &setup,
            "CREATE TABLE nested_row_wait (id INT PRIMARY KEY, a INT, b INT)",
            Vec::new(),
        )
        .expect("table");
    cassie
        .execute_sql(
            &setup,
            "INSERT INTO nested_row_wait VALUES (1, 0, 0)",
            Vec::new(),
        )
        .expect("seed row");
    let first = cassie.create_session("first", None);
    let second = cassie.create_session("second", None);
    for session in [&first, &second] {
        cassie
            .execute_sql(session, "BEGIN", Vec::new())
            .expect("begin READ COMMITTED transaction");
    }
    cassie
        .execute_sql(
            &first,
            "UPDATE nested_row_wait SET a = 10 WHERE id = 1",
            Vec::new(),
        )
        .expect("first update owns row");
    let (wait_reached, wait_reached_rx) = std::sync::mpsc::channel();
    let _wait_observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();

    // Act
    let worker = std::thread::spawn(move || {
        worker_cassie
            .execute_sql(
                &second,
                "WITH changed AS (UPDATE nested_row_wait SET b = 20 WHERE id = 1 RETURNING id) SELECT id FROM changed",
                Vec::new(),
            )
            .expect("nested update after owner commit");
        worker_cassie
            .execute_sql(&second, "COMMIT", Vec::new())
            .expect("nested update commit");
    });
    let worker = wait_for_row_or_cleanup(&wait_reached_rx, &cassie, &first, worker, None);
    let collection = cassie.midge.canonical_collection_name("nested_row_wait");
    let catalog_version = cassie.catalog.version();
    cassie
        .refresh_projection_metadata(&collection)
        .expect("refresh projection metadata while the row is still owned");
    crate::executor::sync_derived_maintenance_debt_external(&cassie, &collection)
        .expect("synchronize derived maintenance debt");
    cassie.catalog.hydrate_cardinality_stats(
        &collection,
        crate::catalog::CollectionCardinalityStats::default(),
    );

    // Assert
    assert!(cassie.catalog.version() > catalog_version);
    assert!(
        !worker.is_finished(),
        "nested waiter completed before owner commit"
    );
    cassie
        .execute_sql(&first, "COMMIT", Vec::new())
        .expect("first commit releases row owner");
    worker.join().expect("nested update worker");
    let result = cassie
        .execute_sql(&setup, "SELECT id, a, b FROM nested_row_wait", Vec::new())
        .expect("final row");
    assert_eq!(
        result.rows(),
        &[vec![Value::Int64(1), Value::Int64(10), Value::Int64(20)]]
    );
}

#[test]
fn should_reject_a_late_repeatable_conflict_without_changing_its_target() {
    // Arrange
    for action in [
        "DO NOTHING",
        "DO UPDATE SET v = excluded.v WHERE FALSE",
        "DO UPDATE SET v = excluded.v",
    ] {
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
            .expect("memory fixture");
        let session = cassie.create_session("tester", None);
        for sql in [
            "CREATE TABLE late_rr_conflicts (id INT PRIMARY KEY, k TEXT UNIQUE, v INT)",
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE",
            "SELECT 1",
        ] {
            cassie
                .execute_sql(&session, sql, Vec::new())
                .expect("old empty view");
        }
        let proposal = cassie.execute_sql(&session, &format!("INSERT INTO late_rr_conflicts VALUES (1, 'key', 9) ON CONFLICT (k) {action} RETURNING id"), Vec::new()).expect("initially uncontested proposal");
        cassie
            .midge
            .put_document(
                "late_rr_conflicts",
                Some("native-winner".to_owned()),
                serde_json::json!({"id":2,"k":"key","v":2}),
            )
            .expect("competing direct document commit");

        // Act
        let committed = cassie.execute_sql(&session, "COMMIT", Vec::new());
        let visible = cassie
            .execute_sql(
                &session,
                "SELECT id, v FROM late_rr_conflicts ORDER BY id",
                Vec::new(),
            )
            .expect("winner remains");

        // Assert
        assert_eq!(proposal.rows(), &[vec![Value::Int64(1)]]);
        assert_eq!(
            committed
                .expect_err("no RR retarget/retry")
                .descriptor()
                .sql_state,
            "40001"
        );
        assert_eq!(session.transaction_status(), "idle");
        assert_eq!(visible.rows(), &[vec![Value::Int64(2), Value::Int64(2)]]);
    }
}

#[test]
fn should_preserve_a_nonarbiter_unique_violation_during_repeatable_commit() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let session = cassie.create_session("tester", None);
    for sql in ["CREATE TABLE other_rr_conflicts (id INT PRIMARY KEY, k TEXT UNIQUE, other_key TEXT UNIQUE, v INT)", "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE", "SELECT 1", "INSERT INTO other_rr_conflicts VALUES (1, 'target', 'collision', 9) ON CONFLICT (k) DO UPDATE SET v = excluded.v RETURNING id"] {
        cassie.execute_sql(&session, sql, Vec::new()).expect("uncontested arbiter");
    }
    cassie
        .midge
        .put_document(
            "other_rr_conflicts",
            Some("native-winner".to_owned()),
            serde_json::json!({"id":2,"k":"different","other_key":"collision","v":2}),
        )
        .expect("different unique constraint winner");

    // Act
    let committed = cassie.execute_sql(&session, "COMMIT", Vec::new());
    let visible = cassie
        .execute_sql(
            &session,
            "SELECT id, v FROM other_rr_conflicts ORDER BY id",
            Vec::new(),
        )
        .expect("winner remains");

    // Assert
    assert_eq!(
        committed
            .expect_err("nonarbiter violation remains native constraint failure")
            .descriptor()
            .sql_state,
        "23505"
    );
    assert_eq!(session.transaction_status(), "idle");
    assert_eq!(visible.rows(), &[vec![Value::Int64(2), Value::Int64(2)]]);
}

#[test]
fn should_reject_a_late_document_writer_using_a_new_rows_physical_id() {
    // Arrange
    for storage in ["", " WITH (storage = column_store)"] {
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
            .expect("memory fixture");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                &format!("CREATE TABLE same_id_rr_conflicts (id INT PRIMARY KEY, v INT){storage}"),
                Vec::new(),
            )
            .expect("table");
        for sql in [
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE",
            "SELECT 1",
            "INSERT INTO same_id_rr_conflicts VALUES (1, 9)",
        ] {
            cassie
                .execute_sql(&session, sql, Vec::new())
                .expect("new own row against empty view");
        }
        let physical = session
            .transaction_writes()
            .into_values()
            .flat_map(std::collections::BTreeMap::into_keys)
            .next()
            .expect("one actual staged physical id");
        cassie
            .midge
            .put_document(
                "same_id_rr_conflicts",
                Some(physical),
                serde_json::json!({"id":1,"v":2}),
            )
            .expect("same physical id direct publisher");

        // Act
        let committed = cassie.execute_sql(&session, "COMMIT", Vec::new());
        let visible = cassie
            .execute_sql(
                &session,
                "SELECT id, v FROM same_id_rr_conflicts",
                Vec::new(),
            )
            .expect("direct winner remains");

        // Assert
        assert_eq!(
            committed
                .expect_err("new own row cannot overwrite a newer direct publisher")
                .descriptor()
                .sql_state,
            "40001"
        );
        assert_eq!(session.transaction_status(), "idle");
        assert_eq!(visible.rows(), &[vec![Value::Int64(1), Value::Int64(2)]]);
    }
}

pub(super) fn run_blocked_update(
    setup: &[&str],
    update: &'static str,
) -> (Cassie, CassieSession, QueryResult) {
    let (cassie, owner, updated) = run_blocked_update_result(setup, update);
    (cassie, owner, updated.expect("waiter succeeds"))
}

fn run_blocked_update_result(
    setup: &[&str],
    update: &'static str,
) -> (Cassie, CassieSession, Result<QueryResult, CassieError>) {
    run_blocked_sql_result(setup, update, true)
}

fn run_blocked_sql_result(
    setup: &[&str],
    sql: &'static str,
    explicit_waiter: bool,
) -> (Cassie, CassieSession, Result<QueryResult, CassieError>) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    let owner = cassie.create_session("owner", None);
    let waiter = cassie.create_session("waiter", None);
    for sql in setup {
        cassie
            .execute_sql(&owner, sql, vec![])
            .expect("owner setup");
    }
    if explicit_waiter {
        cassie
            .execute_sql(&waiter, "BEGIN", vec![])
            .expect("begin waiter");
    }
    let (wait_reached, boundary) = std::sync::mpsc::channel();
    let _observer = crate::app::install_row_wait_observer(wait_reached);
    let worker_cassie = cassie.clone();
    let worker = std::thread::spawn(move || {
        let result = worker_cassie.execute_sql(&waiter, sql, vec![])?;
        if explicit_waiter {
            worker_cassie.execute_sql(&waiter, "COMMIT", vec![])?;
        }
        Ok(result)
    });
    let worker = wait_for_row_or_cleanup(&boundary, &cassie, &owner, worker, None);
    cassie
        .execute_sql(&owner, "COMMIT", vec![])
        .expect("release owner");
    let updated = worker.join().expect("waiter completes");
    (cassie, owner, updated)
}

#[test]
fn should_publish_staged_ddl_while_a_read_committed_update_waits_for_the_owner() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_catalog_wait (id INT PRIMARY KEY, n INT)",
        "INSERT INTO rc_catalog_wait VALUES (1, 0)",
        "BEGIN",
        "UPDATE rc_catalog_wait SET n = n + 1 WHERE id = 1",
        "CREATE TABLE staged_during_row_ownership (id INT PRIMARY KEY)",
        "SET LOCAL statement_timeout = '3000'",
    ];

    // Act
    let (cassie, _, updated) = run_blocked_update(
        &setup,
        "UPDATE rc_catalog_wait SET n = n + 1 WHERE id = 1 RETURNING n",
    );
    let reader = cassie.create_session("reader", None);
    let visible = cassie
        .execute_sql(&reader, "SELECT n FROM rc_catalog_wait", vec![])
        .expect("both committed updates are visible");
    let published_ddl = cassie
        .execute_sql(
            &reader,
            "SELECT id FROM staged_during_row_ownership",
            vec![],
        )
        .expect("the owner's table was published");

    // Assert
    assert_eq!(updated.rows(), &[vec![Value::Int64(2)]]);
    assert_eq!(visible.rows(), &[vec![Value::Int64(2)]]);
    assert_eq!(published_ddl.rows(), &[] as &[Vec<Value>]);
}

#[test]
fn should_reject_a_waiting_update_when_the_owner_changes_its_target_layout() {
    // Arrange
    let setup = [
        "CREATE TABLE rc_layout_wait (id INT PRIMARY KEY, n INT)",
        "INSERT INTO rc_layout_wait VALUES (1, 0)",
        "BEGIN",
        "ALTER TABLE rc_layout_wait ADD COLUMN added INT",
        "UPDATE rc_layout_wait SET n = n + 1 WHERE id = 1",
        "SET LOCAL statement_timeout = '3000'",
    ];

    // Act
    let (cassie, owner, updated) =
        run_blocked_update_result(&setup, "UPDATE rc_layout_wait SET n = n + 1 WHERE id = 1");
    let visible = cassie
        .execute_sql(&owner, "SELECT n, added FROM rc_layout_wait", vec![])
        .expect("read the owner's published layout and row");

    // Assert
    assert_eq!(
        updated
            .expect_err("the waiting update cannot use its old target descriptor")
            .descriptor()
            .sql_state,
        "40001"
    );
    assert_eq!(visible.rows(), &[vec![Value::Int64(1), Value::Null]]);
}

fn run_waiting_update(update: &'static str) -> (QueryResult, QueryResult) {
    let (cassie, owner, updated) = run_blocked_update(
        &[
            "CREATE TABLE rc_targets (id INT PRIMARY KEY, eligible BOOLEAN, n INT)",
            "INSERT INTO rc_targets VALUES (1, true, 0), (2, false, 0), (3, true, 0)",
            "BEGIN",
            "UPDATE rc_targets SET n = 1 WHERE id = 1",
            "UPDATE rc_targets SET eligible = true WHERE id = 2",
            "UPDATE rc_targets SET eligible = false WHERE id = 3",
        ],
        update,
    );
    let stored = cassie
        .execute_sql(&owner, "SELECT n FROM rc_targets ORDER BY id", vec![])
        .expect("committed counters");

    (updated, stored)
}

fn assert_waited_on_initial_targets((updated, stored): (QueryResult, QueryResult)) {
    assert_eq!(updated.command(), "UPDATE 1");
    assert_eq!(updated.rows(), &[vec![Value::Int64(1)]]);
    assert_eq!(
        stored.rows(),
        &[
            vec![Value::Int64(2)],
            vec![Value::Int64(0)],
            vec![Value::Int64(0)]
        ]
    );
}

#[test]
fn should_recheck_only_initial_update_targets_after_a_read_committed_row_wait() {
    // Arrange
    let update = "UPDATE rc_targets SET n = n + 1 WHERE eligible RETURNING id";

    // Act
    let result = run_waiting_update(update);

    // Assert
    assert_waited_on_initial_targets(result);
}

#[test]
fn should_recheck_only_initial_joined_targets_after_a_read_committed_row_wait() {
    // Arrange
    let update = "UPDATE rc_targets t SET n = t.n + s.delta FROM (VALUES (1)) s(delta) \
                  WHERE t.eligible AND s.delta = 1 RETURNING t.id";

    // Act
    let result = run_waiting_update(update);

    // Assert
    assert_waited_on_initial_targets(result);
}

fn run_waiting_subquery_update(update: &'static str) -> QueryResult {
    run_blocked_update(
        &[
            "CREATE TABLE rc_snapshot_target (id INT PRIMARY KEY, n INT)",
            "CREATE TABLE rc_snapshot_source (id INT PRIMARY KEY, n INT)",
            "INSERT INTO rc_snapshot_target VALUES (1, 0)",
            "INSERT INTO rc_snapshot_source VALUES (1, 10)",
            "BEGIN",
            "UPDATE rc_snapshot_source SET n = 99 WHERE id = 1",
            "UPDATE rc_snapshot_target SET n = 1 WHERE id = 1",
        ],
        update,
    )
    .2
}

#[test]
fn should_read_scalar_subqueries_from_statement_start_after_a_row_wait() {
    // Arrange
    let update = "UPDATE rc_snapshot_target t \
        SET n = t.n + (SELECT s.n FROM rc_snapshot_source s WHERE s.id = 1) \
        WHERE t.id = 1 AND (SELECT s.n FROM rc_snapshot_source s WHERE s.id = 1) = 10 \
        RETURNING n, EXISTS (SELECT 1 FROM rc_snapshot_source s WHERE s.n = 10)";

    // Act
    let updated = run_waiting_subquery_update(update);

    // Assert
    assert_eq!(updated.rows(), &[vec![Value::Int64(11), Value::Bool(true)]]);
}

#[test]
fn should_read_returning_subqueries_from_statement_start_after_a_row_wait() {
    // Arrange
    let update = "UPDATE rc_snapshot_target SET n = n + 1 WHERE id = 1 \
        RETURNING n, EXISTS (SELECT 1 FROM rc_snapshot_source s WHERE s.n = 10)";

    // Act
    let updated = run_waiting_subquery_update(update);

    // Assert
    assert_eq!(updated.rows(), &[vec![Value::Int64(2), Value::Bool(true)]]);
}

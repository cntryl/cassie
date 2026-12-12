//! Interrupt the active join at an actual candidate boundary on this test thread.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::app::{Cassie, CassieError, CassieSession};
use crate::runtime::{QueryCancellationHandle, QueryExecutionControls, QueryMemoryReservation};
use crate::types::Value;

use super::tests::indexed_facts_fixture;

const REPORT: &str = "SELECT f.id, f.net FROM chain_indexed_facts AS f
    JOIN chain_categories AS c ON c.id = f.category_id
    WHERE f.region_id = 1 AND f.day_id BETWEEN 10 AND 12 ORDER BY f.id";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Step {
    Collect(usize),
    Order,
    Replay(usize),
    Scan,
    Remember(i64),
    Reuse(i64),
}

enum Fault {
    Pressure,
    SharedPressure(cassie_core::request::RequestMemory),
    Pause(mpsc::Sender<()>, mpsc::Receiver<()>),
    Cancel(QueryCancellationHandle),
    IndependentError,
}

thread_local! {
    static FAILURES: RefCell<VecDeque<(Step, Fault)>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn at(
    controls: &QueryExecutionControls,
    step: Step,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    let fault =
        FAILURES.with_borrow_mut(|failures| failures.pop_front_if(|(target, _)| *target == step));
    match fault {
        None => Ok(None),
        Some((_, Fault::Pressure)) => {
            // Leave the next real allocation one or more bytes short. Release
            // this competing owner when the operation exits.
            let available =
                controls.query_memory_budget_bytes - controls.current_query_memory_bytes();
            controls.reserve_query_memory(available).map(Some)
        }
        Some((_, Fault::SharedPressure(pool))) => {
            let lease = pool
                .reserve(pool.budget() - pool.current_bytes())
                .expect("competing shared admission");
            Ok(Some(QueryMemoryReservation::from_core(lease)))
        }
        Some((_, Fault::Pause(ready, resume))) => {
            ready.send(()).expect("writer awaiting replay");
            resume
                .recv_timeout(Duration::from_secs(10))
                .expect("writer committed");
            Ok(None)
        }
        Some((_, Fault::Cancel(handle))) => {
            handle.cancel();
            Ok(None)
        }
        Some((_, Fault::IndependentError)) => Err(CassieError::ResourceLimit(
            "query memory budget exceeded: 8 > 7".into(),
        )),
    }
}

fn run(
    cassie: &Cassie,
    session: &CassieSession,
    controls: &QueryExecutionControls,
    script: impl IntoIterator<Item = (Step, Fault)>,
) -> Result<Vec<Vec<Value>>, CassieError> {
    run_query(cassie, session, controls, REPORT, script)
}

fn run_query(
    cassie: &Cassie,
    session: &CassieSession,
    controls: &QueryExecutionControls,
    sql: &str,
    script: impl IntoIterator<Item = (Step, Fault)>,
) -> Result<Vec<Vec<Value>>, CassieError> {
    let parsed = crate::sql::parse_statement(sql).expect("parse");
    let bound = crate::sql::bind(parsed, &cassie.catalog).expect("bind");
    let logical = crate::planner::logical::plan(&bound).expect("plan");
    let plan = Arc::new(crate::planner::physical::build(logical));
    FAILURES.with_borrow_mut(|failures| failures.extend(script));
    let result =
        crate::executor::run_with_session_controls(cassie, Some(session), &plan, vec![], controls);
    assert!(FAILURES.take().is_empty(), "missed candidate boundary");
    result
        .map(|result| result.rows().to_vec())
        .map_err(CassieError::from)
}

#[test]
fn should_release_join_memory_when_cancelled_during_candidate_ordering_or_replay() {
    for step in [Step::Order, Step::Replay(1)] {
        // Arrange
        let (cassie, session) = indexed_facts_fixture();
        let handle = QueryCancellationHandle::new();
        let controls = cassie
            .runtime
            .query_controls_with_cancellation(Instant::now(), handle.clone());
        let before = cassie.runtime.snapshot();

        // Act
        let result = run(
            &cassie,
            &session,
            &controls,
            [(step, Fault::Cancel(handle))],
        );
        let after = cassie.runtime.snapshot();

        // Assert
        assert!(
            matches!(result, Err(CassieError::QueryCanceled)),
            "{step:?}"
        );
        assert_eq!(after.joins.executions, before.joins.executions);
        assert_eq!(
            after.read_paths.collection_scan_rows,
            before.read_paths.collection_scan_rows
        );
        let completed = after.read_paths.index_seek_scans - before.read_paths.index_seek_scans;
        assert_eq!(completed, u64::from(step == Step::Replay(1)));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_retry_the_pinned_scan_after_discarding_an_incomplete_join_attempt() {
    for step in [Step::Collect(1), Step::Replay(1)] {
        // Arrange
        let (cassie, session) = indexed_facts_fixture();
        let controls = cassie.runtime.query_controls(Instant::now());
        let owner = session
            .capture_statement_read(&cassie.midge, &cassie.default_database, &controls)
            .expect("capture before commit");
        let pinned = controls.with_statement_read(Some(owner));
        let writer = cassie.create_session("root", None);
        cassie
            .execute_sql(
                &writer,
                "UPDATE chain_indexed_facts SET net = 99 WHERE id = 3",
                vec![],
            )
            .expect("new committed version");
        let before = cassie.runtime.snapshot();

        // Act
        let result =
            run(&cassie, &session, &pinned, [(step, Fault::Pressure)]).expect("scan fallback");
        let after = cassie.runtime.snapshot();
        drop(pinned);
        let fresh = cassie
            .execute_sql(&session, REPORT, vec![])
            .expect("new statement");

        // Assert
        assert_eq!(
            result,
            [
                vec![Value::Int64(2), Value::Int64(5)],
                vec![Value::Int64(3), Value::Int64(7)],
                vec![Value::Int64(4), Value::Int64(11)],
            ]
        );
        assert_eq!(fresh.rows()[1][1], Value::Int64(99));
        assert_eq!(after.joins.executions - before.joins.executions, 1);
        assert_eq!(
            after.joins.output_rows_total - before.joins.output_rows_total,
            3
        );
        assert_eq!(
            after.read_paths.collection_scan_rows - before.read_paths.collection_scan_rows,
            6
        );
        assert_eq!(
            after.read_paths.collection_scan_fields - before.read_paths.collection_scan_fields,
            5,
            "the heap scan must drop the optional index projection"
        );
        assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_keep_a_filtered_report_available_when_composite_index_verification_does_not_fit() {
    for layout in ["heap", "columnar"] {
        for (budget, ranges, seeks) in [(256 * 1024, 0, 3), (1024 * 1024, 1, 1)] {
            // Arrange
            let mut config = crate::config::CassieRuntimeConfig::default();
            config.limits.query_memory_budget_bytes = budget;
            config.limits.execution_result_cache_enabled =
                crate::config::ExecutionResultCacheEnabled::disabled();
            let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
            cassie.startup().expect("bootstrap");
            let session = cassie.create_session("root", None);
            let sql = |query: &str| cassie.execute_sql(&session, query, vec![]).expect("SQL");
            sql(&format!(
                "CREATE TABLE fact (id TEXT PRIMARY KEY, region INT NOT NULL,
                day INT NOT NULL, k INT, net INT) USING {layout}"
            ));
            sql(&format!(
                "CREATE TABLE dim (id INT PRIMARY KEY, label TEXT) USING {layout}"
            ));
            sql("INSERT INTO dim VALUES (1, 'one')");
            sql("INSERT INTO fact VALUES
                ('iii1',1,1,1,1), ('iii2',1,2,1,2), ('iii3',1,0,1,3)");
            let query = "SELECT d.label, SUM(f.net) FROM fact AS f JOIN dim AS d ON f.k=d.id
                WHERE f.region=1 AND f.day BETWEEN 0 AND 2 GROUP BY d.label";
            let expected = sql(query);
            sql("CREATE INDEX fr ON fact(region,day)");
            let before = cassie.runtime.snapshot();

            // Act
            let result = sql(query);
            let after = cassie.runtime.snapshot();

            // Assert
            assert_eq!(
                expected.rows(),
                &[vec![Value::String("one".into()), Value::Int64(6)]]
            );
            assert_eq!(result.rows(), expected.rows());
            assert_eq!(after.joins.executions - before.joins.executions, 1);
            assert_eq!(after.joins.last_strategy, "indexed_join_chain");
            assert_eq!(
                after.read_paths.range_scans - before.read_paths.range_scans,
                ranges
            );
            assert_eq!(
                after.read_paths.collection_scans - before.read_paths.collection_scans,
                1 - ranges
            );
            assert_eq!(
                after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
                seeks,
                "the fallback disables both optional directories"
            );
        }
    }
}

#[test]
fn should_propagate_a_second_refusal_from_the_driver_scan_without_retrying() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let before = cassie.runtime.snapshot().joins.executions;

    // Act
    let result = run(
        &cassie,
        &session,
        &controls,
        [
            (Step::Replay(1), Fault::Pressure),
            (Step::Scan, Fault::Pressure),
        ],
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.request_memory().budget_refusal_revision(), 2);
    assert_eq!(cassie.runtime.snapshot().joins.executions, before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_propagate_a_lookalike_resource_error_after_an_earlier_request_denial() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    controls
        .reserve_query_memory(controls.query_memory_budget_bytes + 1)
        .expect_err("unrelated earlier refusal");
    let before = cassie.runtime.snapshot().joins.executions;

    // Act
    let result = run(
        &cassie,
        &session,
        &controls,
        [(Step::Replay(1), Fault::IndependentError)],
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
    assert_eq!(cassie.runtime.snapshot().joins.executions, before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

const SCANNED_REPORT: &str = "SELECT f.id, f.net FROM chain_indexed_facts AS f
    JOIN chain_categories AS c ON c.id = f.category_id
    WHERE f.id BETWEEN 2 AND 4 ORDER BY f.id";

#[test]
fn should_drop_unpublished_rows_on_directory_growth_or_replay_refusal() {
    for query in [SCANNED_REPORT, REPORT] {
        for (step, attempted) in [(Step::Remember(2), 2), (Step::Reuse(1), 1)] {
            // Arrange
            let (cassie, session) = indexed_facts_fixture();
            let controls = cassie.runtime.query_controls(Instant::now());
            let before = cassie.runtime.snapshot();

            // Act
            let rows = run_query(
                &cassie,
                &session,
                &controls,
                query,
                [(step, Fault::Pressure)],
            )
            .expect("retry once");
            let after = cassie.runtime.snapshot();

            // Assert
            assert_eq!(
                rows,
                [
                    vec![Value::Int64(2), Value::Int64(5)],
                    vec![Value::Int64(3), Value::Int64(7)],
                    vec![Value::Int64(4), Value::Int64(11)],
                ]
            );
            assert_eq!(after.joins.executions - before.joins.executions, 1);
            assert_eq!(
                after.joins.output_rows_total - before.joins.output_rows_total,
                3
            );
            assert_eq!(
                after.joins.right_input_rows_total - before.joins.right_input_rows_total,
                3
            );
            assert_eq!(
                after.read_paths.collection_scans - before.read_paths.collection_scans,
                1
            );
            assert_eq!(
                after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
                attempted + 3
            );
            assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

#[test]
fn should_retry_a_unique_driver_without_losing_its_equality_lookup() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    let query = SCANNED_REPORT.replace("f.id BETWEEN 2 AND 4", "f.id = 2");
    let controls = cassie.runtime.query_controls(Instant::now());
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let rows = run_query(
        &cassie,
        &session,
        &controls,
        &query,
        [(Step::Remember(1), Fault::Pressure)],
    )
    .expect("retain unique anchor");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(rows, [vec![Value::Int64(2), Value::Int64(5)]]);
    assert_eq!(after.collection_scans, before.collection_scans);
    assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_reuse_state_when_a_shared_lease_is_refused() {
    // Arrange
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(8 * 1024 * 1024);
    let cassie = Cassie::new_in_memory_with_config(config).expect("shared memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE small_facts (id INT PRIMARY KEY, k INT)",
        "CREATE TABLE small_dim (id INT PRIMARY KEY)",
        "INSERT INTO small_facts VALUES (1, 7), (2, 7)",
        "INSERT INTO small_dim VALUES (7)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    let controls = cassie.runtime.query_controls(Instant::now());
    let pool = cassie.runtime.shared_query_memory_for_sort_test();
    let initial = pool.current_bytes();
    let before = cassie.runtime.snapshot().read_paths;
    let sql = "SELECT f.id FROM small_facts AS f JOIN small_dim AS d ON d.id=f.k
               WHERE d.id = 7 ORDER BY f.id";

    // Act
    let rows = run_query(
        &cassie,
        &session,
        &controls,
        sql,
        [(Step::Reuse(7), Fault::SharedPressure(pool.clone()))],
    )
    .expect("ordinary lookups under restored shared allowance");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(rows, [vec![Value::Int64(1)], vec![Value::Int64(2)]]);
    assert_eq!(after.index_seek_scans - before.index_seek_scans, 3);
    assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(pool.current_bytes(), initial);
}

#[test]
fn should_release_probe_owners_without_retrying_an_interruption_or_independent_error() {
    for step in [Step::Remember(2), Step::Reuse(1)] {
        for cancel in [true, false] {
            // Arrange
            let (cassie, session) = indexed_facts_fixture();
            let handle = QueryCancellationHandle::new();
            let controls = cassie
                .runtime
                .query_controls_with_cancellation(Instant::now(), handle.clone());
            let fault = if cancel {
                Fault::Cancel(handle)
            } else {
                Fault::IndependentError
            };
            let before = cassie.runtime.snapshot();

            // Act
            let result = run(&cassie, &session, &controls, [(step, fault)]);
            let after = cassie.runtime.snapshot();

            // Assert
            if cancel {
                assert!(matches!(result, Err(CassieError::QueryCanceled)));
            } else {
                assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
            }
            assert_eq!(before.joins.executions, after.joins.executions);
            assert_eq!(
                before.read_paths.collection_scans,
                after.read_paths.collection_scans
            );
            assert_eq!(controls.request_memory().budget_refusal_revision(), 0);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

#[test]
fn should_stop_after_a_second_refusal_following_probe_replay() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let before = cassie.runtime.snapshot().joins.executions;

    // Act
    let result = run(
        &cassie,
        &session,
        &controls,
        [
            (Step::Reuse(1), Fault::Pressure),
            (Step::Scan, Fault::Pressure),
        ],
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.request_memory().budget_refusal_revision(), 2);
    assert_eq!(cassie.runtime.snapshot().joins.executions, before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_later_probes_on_the_snapshot_pinned_before_replay() {
    // Arrange
    let (cassie, session) = indexed_facts_fixture();
    let controls = cassie.runtime.query_controls(Instant::now());
    let query = REPORT.replace("f.net", "c.label");
    let (ready, wait) = mpsc::channel();
    let (resume, done) = mpsc::channel();
    let database = &cassie;

    // Act
    let pinned = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            wait.recv_timeout(Duration::from_secs(10))
                .expect("first replay");
            let session = database.create_session("root", None);
            database
                .execute_sql(
                    &session,
                    "UPDATE chain_categories SET label = 'new' WHERE id IN (1, 2)",
                    vec![],
                )
                .expect("commit changed dimensions");
            resume.send(()).expect("resume join");
        });
        let rows = run_query(
            database,
            &session,
            &controls,
            &query,
            [(Step::Reuse(1), Fault::Pause(ready, done))],
        )
        .expect("pinned report");
        writer.join().expect("writer");
        rows
    });
    let fresh = cassie
        .execute_sql(&session, &query, vec![])
        .expect("new statement");

    // Assert
    assert_eq!(
        pinned,
        [
            vec![Value::Int64(2), Value::String("hardware".into())],
            vec![Value::Int64(3), Value::String("hardware".into())],
            vec![Value::Int64(4), Value::String("services".into())],
        ]
    );
    assert_eq!(
        fresh.rows(),
        &[2, 3, 4].map(|id| vec![Value::Int64(id), Value::String("new".into())])
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

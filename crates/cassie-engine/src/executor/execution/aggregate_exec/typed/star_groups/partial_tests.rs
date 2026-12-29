//! A complete grouped join can feed compatible consumers whose outputs differ.
use super::super::star_tests::answer;
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;
use std::num::NonZeroUsize;
use std::sync::Arc;

const SEED: &str = "SELECT p.bucket, a.team, SUM(a.amount), COUNT(*) FROM lines a \
    JOIN periods p ON p.id = a.period GROUP BY p.bucket, a.team";
const ROLLUP: &str = "SELECT t.label, GROUPING(t.label), SUM(f.amount), COUNT(*) \
    FROM lines f JOIN periods d ON d.id = f.period JOIN teams t ON t.id = f.team \
    WHERE d.bucket BETWEEN 2 AND 3 GROUP BY ROLLUP(t.label) ORDER BY 2, 1 NULLS LAST";
const TREND: &str = "WITH amounts AS (SELECT d.bucket, SUM(f.amount) AS n \
    FROM lines f JOIN periods d ON d.id = f.period WHERE f.team = 7 GROUP BY d.bucket) \
    SELECT bucket, n, LAG(n) OVER (ORDER BY bucket) FROM amounts ORDER BY bucket";

fn fixture(cap: usize) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 4 * 1024 * 1024;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(32 * 1024 * 1024);
    config.limits.lane_cache_max_bytes = cap;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let db = Cassie::new_in_memory_with_config(config).unwrap();
    db.startup().unwrap();
    let session = db.create_session("root", None);
    for sql in [
        "CREATE TABLE periods (id INT PRIMARY KEY, bucket INT NOT NULL)",
        "CREATE TABLE teams (id INT PRIMARY KEY, label TEXT)",
        "CREATE TABLE lines (id INT PRIMARY KEY, period INT, team INT, amount INT, other INT)",
        "INSERT INTO periods VALUES (10,1),(20,2),(21,2),(30,3)",
        "INSERT INTO teams VALUES (7,'North'),(8,NULL)",
        "INSERT INTO lines VALUES (1,10,7,3,40),(2,20,7,8,50),(3,21,7,2,60), \
            (4,30,7,NULL,70),(5,30,8,9,80),(6,99,7,25,90),(7,30,9,30,100)",
    ] {
        db.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (db, session)
}

fn prepared() -> (Cassie, CassieSession) {
    let (db, session) = fixture(1024 * 1024);
    db.enable_partial_groups_for_diagnostics();
    answer(&db, &session, SEED);
    (db, session)
}

/// Refs #1864
#[test]
fn should_reuse_one_complete_join_for_filtered_rollup_and_window() {
    // Arrange
    use Value::{Int64 as I, Null};
    let (db, session) = prepared();

    // Act
    let (rollup, joins) = answer(&db, &session, ROLLUP);
    let (trend, more) = answer(&db, &session, TREND);

    // Assert
    assert_eq!(joins + more, 0);
    assert_eq!(
        rollup,
        [
            vec![Value::String("North".into()), I(0), I(10), I(3)],
            vec![Null, I(0), I(9), I(1)],
            vec![Null, I(1), I(19), I(4)],
        ]
    );
    assert_eq!(
        trend,
        [
            vec![I(1), I(3), Null],
            vec![I(2), I(10), I(3)],
            vec![I(3), Null, I(10)],
        ]
    );
    assert_eq!(db.partial_group_observations(), (1, 2, 5));
}

/// Refs #1864
#[test]
fn should_check_partial_measure_filter_and_live_surviving_dimension() {
    // Arrange
    let (db, session) = prepared();

    // Act
    let (other, _) = answer(&db, &session, &TREND.replace("f.amount", "f.other"));
    let (detail, _) = answer(&db, &session, &TREND.replace("f.team = 7", "f.period = 10"));
    let unsupported = db.partial_group_observations();
    db.execute_sql(
        &session,
        "UPDATE teams SET label='South' WHERE id=7",
        vec![],
    )
    .unwrap();
    let (updated, _) = answer(&db, &session, ROLLUP);

    // Assert
    assert_eq!(other[1][1], Value::Int64(110));
    assert_eq!(detail[0][1], Value::Int64(3));
    assert_eq!(unsupported, (1, 0, 5));
    assert_eq!(updated[0][0], Value::String("South".into()));
    assert_eq!(db.partial_group_observations(), (1, 1, 5));
}

/// Refs #1864
#[test]
fn should_bypass_staged_and_changed_sources_before_replaying_partials() {
    // Arrange
    let (db, session) = prepared();
    let write = |sql: &str| {
        db.execute_sql(&session, sql, vec![]).unwrap();
    };

    // Act
    write("BEGIN");
    write("UPDATE lines SET amount=20 WHERE id=2");
    let staged = answer(&db, &session, TREND).0;
    write("ROLLBACK");
    let rolled_back = answer(&db, &session, TREND).0;
    write("UPDATE periods SET bucket=1 WHERE id=20");
    let moved = answer(&db, &session, TREND).0;

    // Assert
    assert_eq!(staged[1][1], Value::Int64(22));
    assert_eq!(rolled_back[1][1], Value::Int64(10));
    assert_eq!(moved[1][1], Value::Int64(2));
    assert_eq!(db.partial_group_observations().1, 1);
}

/// Refs #1864
#[test]
fn should_preserve_pinned_partial_read_across_fact_commit() {
    // Arrange
    let (db, session) = prepared();
    let db = Arc::new(db);
    let other = Arc::clone(&db);
    let writer = db.create_session("root", None);
    let hook = crate::executor::JoinReadProbe::install(move || {
        other
            .execute_sql(&writer, "UPDATE lines SET amount=12 WHERE id=3", vec![])
            .unwrap();
    });

    // Act
    let pinned = answer(&db, &session, ROLLUP).0;
    drop(hook);
    let current = answer(&db, &session, ROLLUP).0;

    // Assert
    assert_eq!(pinned[0][2], Value::Int64(10));
    assert_eq!(current[0][2], Value::Int64(20));
    assert_eq!(db.partial_group_observations().1, 1);
}

/// Refs #1864
#[test]
fn should_skip_partial_retention_without_full_input_admission_and_opt_in() {
    for (enabled, cap, filtered) in [(false, 65536, false), (true, 1, false), (true, 65536, true)] {
        // Arrange
        let (db, session) = fixture(cap);
        if enabled {
            db.enable_partial_groups_for_diagnostics();
        }
        let seed = if filtered {
            SEED.replace("GROUP BY", "WHERE a.team=8 GROUP BY")
        } else {
            SEED.to_owned()
        };

        // Act
        answer(&db, &session, &seed);
        let (trend, _) = answer(&db, &session, TREND);

        // Assert
        assert_eq!(trend[1][1], Value::Int64(10));
        assert_eq!(db.partial_group_observations(), (0, 0, 0));
    }
}

/// Refs #1864
#[test]
fn should_release_pinned_partial_groups_on_cancellation_under_shared_pressure() {
    // Arrange
    let (db, session) = prepared();
    let db = Arc::new(db);
    let first = db.partial_group_bytes();
    let cancel = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = db
        .runtime
        .query_controls_with_cancellation(std::time::Instant::now(), cancel.clone());
    let owner = Arc::clone(&db);
    let hook = crate::executor::JoinReadProbe::install(move || {
        let pool = owner.runtime.shared_query_memory_for_sort_test();
        assert!(pool.reserve(pool.budget()).is_err());
        assert_eq!(owner.partial_group_bytes(), 0);
        assert_eq!(
            owner.runtime.finished_inputs.metrics()["retained_bytes"],
            first
        );
        cancel.cancel();
    });

    // Act
    let result = db.execute_sql_with_controls(
        &session,
        TREND,
        vec![],
        cassie_runtime::cache::ExecutionMode::SimpleQuery,
        &controls,
    );
    drop(hook);

    // Assert
    assert!(first > 0);
    assert!(matches!(
        result,
        Err(cassie_runtime::CassieError::QueryCanceled)
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(db.runtime.finished_inputs.metrics()["retained_bytes"], 0);
    assert_eq!(db.partial_group_observations(), (1, 0, 0));
}

/// Refs #1864
#[test]
fn should_reclaim_optional_partial_groups_from_the_producer_request() {
    // Arrange
    let (db, session) = fixture(1024 * 1024);
    db.enable_partial_groups_for_diagnostics();
    // Warm the ordinary dimension on a different request.
    answer(&db, &session, TREND);
    let controls = db.runtime.query_controls(std::time::Instant::now());
    db.execute_sql_with_controls(
        &session,
        SEED,
        vec![],
        cassie_runtime::cache::ExecutionMode::SimpleQuery,
        &controls,
    )
    .unwrap();
    let held = db.partial_group_bytes();

    // Act
    let pressure = controls.reserve_query_memory(controls.request_memory().budget());

    // Assert
    assert!(held > 0);
    assert!(pressure.is_ok());
    assert_eq!(db.partial_group_bytes(), 0);
    drop(pressure);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_keep_detail_input_pauses_on_the_ordinary_fold() {
    // Arrange
    let (db, session) = prepared();
    let mut cancel = cassie_runtime::controls::QueryCancellationHandle::new();
    let (selected, resume) =
        cassie_runtime::controls::test_pause::aggregate::pause_direct_handle_after_aggregate_input(
            &mut cancel,
        );
    let controls = db
        .runtime
        .query_controls_with_cancellation(std::time::Instant::now(), cancel);
    resume.send(()).unwrap();

    // Act
    let result = db
        .execute_sql_with_controls(
            &session,
            TREND,
            vec![],
            cassie_runtime::cache::ExecutionMode::SimpleQuery,
            &controls,
        )
        .unwrap();

    // Assert
    selected.try_recv().expect("retained detail input");
    assert_eq!(result.rows()[1][1], Value::Int64(10));
    assert_eq!(db.partial_group_observations(), (1, 0, 5));
}

/// Refs #1864
#[test]
fn should_run_a_filtered_query_once_without_room_for_partial_decoding() {
    // Arrange
    let (db, session) = prepared();
    let controls = db.runtime.query_controls(std::time::Instant::now());
    let memory = controls.request_memory();
    let held = controls
        .reserve_query_memory(memory.budget() - (256 * 1024 - 1))
        .unwrap();
    let before = memory.budget_refusal_revision();

    // Act
    let rows = db
        .execute_sql_with_controls(
            &session,
            TREND,
            vec![],
            cassie_runtime::cache::ExecutionMode::SimpleQuery,
            &controls,
        )
        .unwrap()
        .rows()
        .to_vec();
    let constrained = db.partial_group_observations();
    drop(held);
    let (unconstrained, _) = answer(&db, &session, TREND);

    // Assert
    assert_eq!(before, memory.budget_refusal_revision());
    assert_eq!(constrained, (1, 0, 5));
    assert_eq!(rows, unconstrained);
    assert_eq!(db.partial_group_observations(), (1, 1, 5));
}

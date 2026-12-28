use super::star::take_preparations;
use super::star_tests::{answer, ledger, LEDGER};
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeLimits;
use crate::executor::QueryError;
use crate::planner::physical::PhysicalPlan;
use crate::types::Value;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;
use std::sync::Arc;
use std::time::Instant;

const COUNT: &str = "SELECT COUNT(*) AS lines FROM postings p \
    JOIN accounts a ON a.id = p.account_id JOIN journals j ON j.id = p.journal_id \
    WHERE j.posted_on < DATE '2025-10-01'";

fn plan(cassie: &Cassie, session: &CassieSession, sql: &str) -> Arc<PhysicalPlan> {
    let parsed = crate::sql::parse_statement(sql).expect("query");
    let logical =
        super::super::super::build_logical_plan_in_session(cassie, Some(session), &parsed)
            .expect("logical plan");
    Arc::new(cassie_planner::physical::build(logical))
}

fn run(
    cassie: &Cassie,
    session: &CassieSession,
    plan: &Arc<PhysicalPlan>,
) -> Result<Vec<Value>, QueryError> {
    let controls = cassie.runtime.query_controls(Instant::now());
    let result =
        crate::executor::run_with_session_controls(cassie, Some(session), plan, vec![], &controls)?;
    Ok(result.rows()[0].clone())
}

/// Refs #1864
#[test]
fn should_prepare_a_cached_scalar_star_report_only_once() {
    // Arrange
    let (cassie, session) = ledger();
    take_preparations();

    // Act
    let first = answer(&cassie, &session, LEDGER);
    let second = answer(&cassie, &session, LEDGER);

    // Assert
    assert_eq!(
        first,
        (
            vec![vec![Value::Int64(500), Value::Int64(200), Value::Int64(2)]],
            0
        )
    );
    assert_eq!(second, first);
    assert_eq!(take_preparations(), 1);
}

/// Refs #1864
#[test]
fn should_rebuild_join_results_after_a_committed_dimension_change() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, LEDGER);
    take_preparations();
    let first = run(&cassie, &session, &physical).expect("first report");
    cassie
        .execute_sql(
            &session,
            "UPDATE accounts SET kind = 'expense' WHERE id = 1",
            vec![],
        )
        .expect("dimension write");

    // Act
    let second = run(&cassie, &session, &physical).expect("fresh report");

    // Assert
    assert_eq!(
        first,
        [Value::Int64(500), Value::Int64(200), Value::Int64(2)]
    );
    assert_eq!(
        second,
        [Value::Int64(0), Value::Int64(-300), Value::Int64(2)]
    );
}

/// Refs #1864
#[test]
fn should_keep_aggregate_state_private_to_each_concurrent_execution() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, LEDGER);
    let first = run(&cassie, &session, &physical).expect("prepare");
    let barrier = std::sync::Barrier::new(2);

    // Act
    let results = std::thread::scope(|scope| {
        let workers = [0, 1].map(|_| {
            scope.spawn(|| {
                let session = cassie.create_session("tester", None);
                take_preparations();
                barrier.wait();
                let values = run(&cassie, &session, &physical).expect("execution");
                (values, take_preparations())
            })
        });
        workers.map(|worker| worker.join().expect("worker"))
    });

    // Assert
    for (values, preparations) in results {
        assert_eq!(values, first);
        assert_eq!(preparations, 0);
    }
}

/// Refs #1864
#[test]
fn should_discard_a_descriptor_after_editing_the_last_shared_plan_owner() {
    // Arrange
    let (cassie, session) = ledger();
    let mut physical = plan(&cassie, &session, LEDGER);
    let old = run(&cassie, &session, &physical).expect("prepare");
    let replacement = plan(&cassie, &session, COUNT);
    take_preparations();

    // Act
    Arc::make_mut(&mut physical).logical = replacement.logical.clone();
    let changed = run(&cassie, &session, &physical).expect("edited query");

    // Assert
    assert_eq!(old, [Value::Int64(500), Value::Int64(200), Value::Int64(2)]);
    assert_eq!(changed, [Value::Int64(5)]);
    assert_eq!(take_preparations(), 1);
}

/// Refs #1864
#[test]
fn should_require_the_original_catalog_owner_for_a_shared_plan() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, COUNT);
    let first = run(&cassie, &session, &physical).expect("prepare");
    let (other, other_session) = ledger();
    let mut detached = cassie.clone();
    detached.catalog = cassie.catalog.detached_transaction_snapshot();
    take_preparations();

    // Act
    let independent = run(&other, &other_session, &physical).expect("independent owner");
    let scoped = run(&detached, &session, &physical).expect("detached catalog");

    // Assert
    assert_eq!(independent, first);
    assert_eq!(scoped, first);
    assert_eq!(take_preparations(), 2);
}

/// Refs #1864
#[test]
fn should_recheck_the_effective_search_path_before_reusing_a_plan() {
    // Arrange
    let (cassie, session) = ledger();
    cassie
        .execute_sql(&session, "CREATE SCHEMA alternate", vec![])
        .expect("schema");
    let physical = plan(&cassie, &session, COUNT);
    let first = run(&cassie, &session, &physical).expect("prepare");
    take_preparations();
    session.set_search_path(vec!["alternate".to_owned(), "public".to_owned()]);

    // Act
    let changed = run(&cassie, &session, &physical).expect("another path");

    // Assert
    assert_eq!(changed, first);
    assert_eq!(take_preparations(), 1);
}

/// Refs #1864
#[test]
fn should_reprepare_given_a_catalog_binding_revision_change() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, COUNT);
    let first = run(&cassie, &session, &physical).expect("prepare");
    take_preparations();
    cassie.catalog.bump_version();

    // Act
    let second = run(&cassie, &session, &physical).expect("new catalog");

    // Assert
    assert_eq!(second, first);
    assert_eq!(take_preparations(), 1);
}

/// Refs #1864
#[test]
fn should_decline_reuse_for_an_indexable_fact_equality() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, &format!("{COUNT} AND 10 = p.journal_id"));
    take_preparations();

    // Act
    let first = run(&cassie, &session, &physical).expect("first");
    let second = run(&cassie, &session, &physical).expect("second");

    // Assert
    assert_eq!(first, [Value::Int64(2)]);
    assert_eq!(second, first);
    assert_eq!(take_preparations(), 2);
}

/// Refs #1864
#[test]
fn should_preserve_lazy_integer_overflow_on_a_reused_join_plan() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT SUM(CASE WHEN a.kind = 'asset' THEN p.credit + 2147483647 ELSE 0 END) \
        FROM postings p JOIN accounts a ON a.id = p.account_id \
        JOIN journals j ON j.id = p.journal_id WHERE j.posted_on < DATE '2025-10-01' \
        AND a.kind IN ('revenue', 'expense')";
    let physical = plan(&cassie, &session, sql);
    let first = run(&cassie, &session, &physical).expect("excluded overflow");

    // Act
    let second = run(&cassie, &session, &physical).expect("excluded overflow");

    // Assert
    assert_eq!(first, [Value::Int64(0)]);
    assert_eq!(second, first);
}

/// Refs #1864
#[test]
fn should_rebind_declared_parameters_without_reusing_previous_matches() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, &format!("{COUNT} AND a.kind = $1"));
    let execute = |kind: &str, oid| {
        let controls = cassie.runtime.query_controls(Instant::now());
        crate::executor::run_with_session_parameter_oids_for_operation(
            &cassie,
            Some(&session),
            &physical,
            vec![Value::String(kind.to_owned())],
            &[oid],
            (&controls, None),
        )
        .expect("bound report")
        .rows()[0]
            .clone()
    };
    take_preparations();

    // Act
    let first = execute("asset", 25);
    let second = execute("revenue", 25);
    let separate = execute("revenue", 1043);

    // Assert
    assert_eq!(first, [Value::Int64(2)]);
    assert_eq!(second, [Value::Int64(1)]);
    assert_eq!(separate, second);
    assert_eq!(take_preparations(), 2);
}

/// Refs #1864
#[test]
fn should_preserve_duplicate_matches_with_nullable_dimension_payloads() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT COUNT(t.tag), COUNT(j.activity), COUNT(*) FROM postings p \
        JOIN tags t ON t.account_id = p.account_id JOIN journals j ON j.id = p.journal_id \
        WHERE j.posted_on < DATE '2025-10-01'";
    let physical = plan(&cassie, &session, sql);
    let first = run(&cassie, &session, &physical).expect("first");

    // Act
    let second = run(&cassie, &session, &physical).expect("second");

    // Assert
    assert_eq!(first, [Value::Int64(5), Value::Int64(4), Value::Int64(5)]);
    assert_eq!(second, first);
}

/// Refs #1864
#[test]
fn should_decline_descriptors_above_the_plan_local_size_limit() {
    // Arrange
    let (cassie, session) = ledger();
    let literal = "x".repeat(64 * 1024);
    let physical = plan(
        &cassie,
        &session,
        &format!("{COUNT} AND a.kind = '{literal}'"),
    );
    take_preparations();

    // Act
    let first = run(&cassie, &session, &physical).expect("first");
    let second = run(&cassie, &session, &physical).expect("second");

    // Assert
    assert_eq!(first, [Value::Int64(0)]);
    assert_eq!(second, first);
    assert_eq!(take_preparations(), 2);
}

/// Refs #1864
#[test]
fn should_preserve_the_original_memory_boundary_given_a_warm_plan() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, COUNT);
    run(&cassie, &session, &physical).expect("warm");
    let reference =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let execute = |controls: &QueryExecutionControls| {
        crate::executor::run_with_session_controls(
            &cassie,
            Some(&session),
            &physical,
            vec![],
            controls,
        )
        .map(|result| result.rows()[0].clone())
    };
    let original = execute(&reference).expect("reference");
    let peak = reference.peak_query_memory_bytes();
    let limits = |bytes| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: bytes,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let exact = limits(peak);
    let short = limits(peak - 1);

    // Act
    let accepted = execute(&exact).expect("exact limit");
    let refused = execute(&short);

    // Assert
    assert_eq!(accepted, original);
    assert!(matches!(
        refused.map_err(CassieError::from),
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(exact.current_query_memory_bytes(), 0);
    assert_eq!(short.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_keep_a_cached_star_plan_usable_after_admission_refusal() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, LEDGER);
    let first = run(&cassie, &session, &physical).expect("prepare");
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: 1,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());

    // Act
    let refused = crate::executor::run_with_session_controls(
        &cassie,
        Some(&session),
        &physical,
        vec![],
        &controls,
    );
    let retried = run(&cassie, &session, &physical).expect("new request");

    // Assert
    assert!(matches!(
        refused.map_err(CassieError::from),
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(retried, first);
}

/// Refs #1864
#[test]
fn should_observe_current_cancellation_on_a_warm_scalar_star_plan() {
    // Arrange
    let (cassie, session) = ledger();
    let physical = plan(&cassie, &session, COUNT);
    let first = run(&cassie, &session, &physical).expect("prepare");
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let stopped = crate::executor::run_with_session_controls(
        &cassie,
        Some(&session),
        &physical,
        vec![],
        &controls,
    );
    let retried = run(&cassie, &session, &physical).expect("next request");

    // Assert
    assert!(matches!(
        stopped.map_err(CassieError::from),
        Err(CassieError::QueryCanceled)
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(retried, first);
}

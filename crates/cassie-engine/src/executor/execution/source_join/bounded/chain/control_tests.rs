//! Interrupt the active join at an actual candidate boundary on this test thread.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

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
}

enum Fault {
    Pressure,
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
    let parsed = crate::sql::parse_statement(REPORT).expect("parse");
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
fn should_cancel_while_ordering_or_replaying_and_release_candidate_and_output_memory() {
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
fn should_discard_incomplete_candidates_and_partial_replay_before_retrying_the_pinned_scan() {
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
        assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
        assert_eq!(controls.current_query_memory_bytes(), 0);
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

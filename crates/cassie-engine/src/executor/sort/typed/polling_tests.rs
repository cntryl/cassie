//! Actual clock and cancellation polls at the direct sort boundaries.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

use super::*;
use crate::config::CassieRuntimeLimits;
use crate::executor::QueryError;
use crate::sql::ast::SortDirection;
use cassie_runtime::controls::QueryCancellationHandle;

thread_local! {
    static POLLS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    static CANCEL_SECOND: Cell<Option<QueryCancellationHandle>> = const { Cell::new(None) };
}

pub(in super::super) fn before_poll() {
    POLLS.with(|slot| {
        let (lanes, clocks) = slot.get();
        slot.set((lanes + 1, clocks));
        if lanes == 1 {
            if let Some(handle) = CANCEL_SECOND.with(Cell::take) {
                handle.cancel();
            }
        }
    });
}

pub(in super::super) fn record_clock() {
    POLLS.with(|slot| {
        let (lanes, clocks) = slot.get();
        slot.set((lanes, clocks + 1));
    });
}

fn take() -> (usize, usize) {
    POLLS.with(Cell::take)
}

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn rows(count: usize) -> Vec<BatchRow> {
    (0..count)
        .map(|_| {
            BatchRow::new(vec![
                ("id".into(), Value::Int64(1)),
                ("age".into(), Value::Int64(2)),
            ])
        })
        .collect()
}

fn order() -> [OrderExpr; 2] {
    ["id", "age"].map(|name| OrderExpr {
        expr: Expr::Column(name.into()),
        direction: SortDirection::Asc,
        nulls: None,
        position: None,
    })
}

/// Refs #1864
#[test]
fn should_restart_sort_clock_cadence_per_column_across_batch_splits() {
    // Arrange
    let controls = controls();
    let order = order();
    for (left, right, batch_clocks, column_clocks) in [
        (1, 1, 2, 1),
        (255, 0, 1, 1),
        (256, 0, 1, 1),
        (257, 0, 2, 2),
        (128, 129, 2, 2),
        (3, 254, 2, 2),
        (256, 1, 2, 2),
        (257, 1, 3, 2),
    ] {
        let count = left + right;
        let batches = vec![rows(left), rows(right)];
        take();

        // Act
        let flat = flatten(batches, &controls).expect("flatten");
        let flatten_polls = take();
        let columns = direct_columns(&flat, &order, &controls).expect("columns");
        let column_polls = take();

        // Assert
        assert_eq!(flat.len(), count);
        assert_eq!(columns, Some(vec![0, 1]));
        assert_eq!(flatten_polls, (count + 1, batch_clocks + 1));
        assert_eq!(column_polls, (count * 2, column_clocks * 2));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

/// Refs #1864
#[test]
fn should_leave_bounded_native_keys_to_the_sort_lane_clock() {
    // Arrange
    let controls = controls();
    let order = order();
    let functions = HashMap::new();
    let eval = EvalInput {
        order: &order,
        projection: &[],
        params: &[],
        search_context: None,
        user_functions: &functions,
        session: None,
    };
    let row = rows(1).pop().expect("row");
    take();

    // Act
    let key = direct_key(&row, &order, Some(&[0, 1]), &eval, &controls).expect("native key");
    let polls = take();

    // Assert
    assert_eq!(key.parts.len(), 2);
    assert_eq!(polls, (2, 0));
    drop(key);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_check_every_sort_key_when_a_diagnostic_pause_is_armed() {
    // Arrange
    let mut handle = QueryCancellationHandle::new();
    let _pause = handle.pause_after_copy_row_staged();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        handle,
    );
    let order = order();
    let functions = HashMap::new();
    let eval = EvalInput {
        order: &order,
        projection: &[],
        params: &[],
        search_context: None,
        user_functions: &functions,
        session: None,
    };
    let input = rows(3);
    take();

    // Act
    let columns = direct_columns(&input, &order, &controls).expect("columns");
    let column_polls = take();
    let key = direct_key(&input[1], &order, Some(&[0, 1]), &eval, &controls).expect("native key");
    let key_polls = take();

    // Assert
    assert_eq!(columns, Some(vec![0, 1]));
    assert_eq!(key.parts.len(), 2);
    assert_eq!(column_polls, (6, 6));
    assert_eq!(key_polls, (2, 2));
}

/// Refs #1864
#[test]
fn should_keep_standalone_sort_key_deadline_precedence() {
    // Arrange
    let handle = QueryCancellationHandle::new();
    let mut controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        handle.clone(),
    );
    let order = order();
    let functions = HashMap::new();
    let eval = EvalInput {
        order: &order,
        projection: &[],
        params: &[],
        search_context: None,
        user_functions: &functions,
        session: None,
    };
    let input = rows(1);
    controls.deadline = Some(Instant::now());

    // Act
    let expired = streaming_direct_key(&input[0], &eval, &controls);
    handle.cancel();
    let canceled = streaming_direct_key(&input[0], &eval, &controls);

    // Assert
    assert!(
        matches!(expired, Err(QueryError::General(message)) if message == "query timeout exceeded")
    );
    assert!(matches!(canceled, Err(QueryError::General(message)) if message == "query canceled"));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_stop_sort_column_proof_on_cancellation_between_deadline_checks() {
    // Arrange
    let handle = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        handle.clone(),
    );
    let input = rows(3);
    take();
    CANCEL_SECOND.with(|slot| slot.set(Some(handle)));

    // Act
    let result = direct_columns(&input, &order(), &controls);

    // Assert
    assert!(matches!(result, Err(QueryError::General(message)) if message == "query canceled"));
    assert_eq!(take(), (2, 1));
}

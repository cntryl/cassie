//! Count clocks at the typed control helpers used by row bridges.

use std::cell::Cell;
use std::time::Instant;

use super::{row_bridge::native_columns, QueryError};
use crate::config::CassieRuntimeLimits;
use crate::executor::batch::BatchRow;
use crate::types::Value;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;

thread_local! {
    pub(super) static CLOCKS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn record_clock() {
    CLOCKS.set(CLOCKS.get() + 1);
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

/// Refs #1864
#[test]
fn should_bound_deadline_reads_per_column_in_row_carrier_proof() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    for (count, clocks) in [(255, 1), (256, 1), (257, 2)] {
        let input = rows(count);
        CLOCKS.set(0);

        // Act
        let native = native_columns(&controls, &input, &[0, 1]).expect("column proof");

        // Assert
        assert!(native);
        assert_eq!(CLOCKS.get(), clocks * 2);
    }
}

/// Refs #1864
#[test]
fn should_preserve_typed_proof_checks_during_a_pause() {
    // Arrange
    let mut handle = QueryCancellationHandle::new();
    let _pause = handle.pause_after_copy_row_staged();
    let mut controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        handle.clone(),
    );
    let input = rows(3);
    CLOCKS.set(0);

    // Act
    let native = native_columns(&controls, &input, &[0]).expect("column proof");
    let clocks = CLOCKS.get();
    controls.deadline = Some(Instant::now());
    let expired = native_columns(&controls, &input, &[0]);
    handle.cancel();
    let canceled = native_columns(&controls, &input, &[0]);

    // Assert
    assert!(native);
    assert_eq!(clocks, input.len());
    assert!(matches!(
        expired,
        Err(QueryError::Cassie(CassieError::DeadlineExceeded))
    ));
    assert!(matches!(
        canceled,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
}

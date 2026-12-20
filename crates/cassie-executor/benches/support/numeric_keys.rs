use std::{hint::black_box, time::Instant};

use cassie_bench_support::stress;
use cassie_core::types::{
    extended::{
        numeric::{Numeric, NumericKey},
        ExtendedType,
    },
    semantic::SemanticValue,
    typed::{TypedKey, TypedValue},
    DataType, Value,
};
use cassie_executor::ordering::sort_numeric::{self, NumericProgress};
use cassie_runtime::{
    controls::{ExecutionSettings, QueryCancellationHandle, QueryExecutionControls},
    CassieError,
};
use num_bigint::BigInt;

use super::subsystem_case;

const ROWS: usize = 256;
const WORKSPACE_BYTES: usize = 12;
const RETAINED_BOUND: usize = 16;

fn controls(budget: usize, cancellation: QueryCancellationHandle) -> QueryExecutionControls {
    QueryExecutionControls::with_cancellation(
        ExecutionSettings {
            query_timeout_ms: 0,
            query_memory_budget_bytes: budget,
            ..ExecutionSettings::default()
        },
        Instant::now(),
        cancellation,
    )
}

fn should_normalize_signed_fractional_sort_keys(source: &[Value]) {
    // Arrange
    let controls = controls(WORKSPACE_BYTES, QueryCancellationHandle::new());
    let rank = (-128_i128..128).map(|value| {
        SemanticValue::Typed(TypedKey::Numeric(NumericKey::Finite {
            mantissa: BigInt::from(value * 1_000_000_000_000_000_000 + 125),
            exponent: -2,
        }))
    });

    // Act
    let actual = source.iter().map(|value| build(value, &controls).0);

    // Assert
    assert!(actual.eq(rank));
    assert_eq!(controls.peak_query_memory_bytes(), WORKSPACE_BYTES);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn should_admit_exact_workspace_and_interrupt_at_first_digit(value: &Value) {
    // Arrange
    let kind = DataType::Extended(ExtendedType::Numeric(None));
    let enough = controls(WORKSPACE_BYTES, QueryCancellationHandle::new());
    let short = controls(WORKSPACE_BYTES - 1, QueryCancellationHandle::new());
    let cancellation = QueryCancellationHandle::new();
    let interrupted = controls(WORKSPACE_BYTES, cancellation.clone());
    let mut copies = 0;

    // Act
    let declared = sort_numeric::bound(value, Some(&kind)).expect("NUMERIC retained bound");
    let admitted = build(value, &enough);
    let refused: Result<(SemanticValue, usize), _> = sort_numeric::build(value, &short);
    let canceled: Result<(SemanticValue, usize), _> =
        sort_numeric::build_observing(value, &interrupted, |event| {
            if matches!(event, NumericProgress::DigitCopy) {
                copies += 1;
                cancellation.cancel();
            }
        });

    // Assert
    assert_eq!(declared, Some(RETAINED_BOUND));
    assert_eq!(admitted.1, RETAINED_BOUND);
    assert_eq!(enough.peak_query_memory_bytes(), WORKSPACE_BYTES);
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(short.peak_query_memory_bytes(), 0);
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(copies, 1);
    assert_eq!(interrupted.peak_query_memory_bytes(), WORKSPACE_BYTES);
    for tracker in [&enough, &short, &interrupted] {
        assert_eq!(tracker.current_query_memory_bytes(), 0);
    }
}

fn build(value: &Value, controls: &QueryExecutionControls) -> (SemanticValue, usize) {
    sort_numeric::build(value, controls).expect("controlled NUMERIC key")
}

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    let case = subsystem_case("executor_numeric_sort_keys", "256-controlled", ROWS);
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let source = (-128_i128..128)
            .map(|value| {
                Value::Typed(TypedValue::Numeric(Numeric::Finite {
                    mantissa: BigInt::from(value * 100_000_000_000_000_000_000 + 12_500),
                    scale: 4,
                }))
            })
            .collect::<Vec<_>>();
        should_normalize_signed_fractional_sort_keys(&source);
        should_admit_exact_workspace_and_interrupt_at_first_digit(&source[0]);
        let controls = controls(WORKSPACE_BYTES, QueryCancellationHandle::new());
        runner.measure_counted_batch_with_peak(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("query_memory_budget_bytes", WORKSPACE_BYTES.to_string())
            .parameter("keys_per_invocation", ROWS.to_string())
            .parameter("operations_per_invocation", "1"),
            16,
            || {
                for value in black_box(&source) {
                    black_box(build(black_box(value), &controls));
                }
                1
            },
            || controls.peak_query_memory_bytes(),
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

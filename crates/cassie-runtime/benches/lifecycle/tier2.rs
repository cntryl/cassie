//! Composed runtime operations. Preflight and measurement own distinct controls.
use std::collections::BTreeMap;
use std::hint::black_box;
use std::mem::size_of;
use std::sync::Arc;
use std::time::Instant;

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_core::types::Value;
use cassie_runtime::{
    accounted::AccountedVec,
    controls::{
        ExecutionSettings, QueryExecutionControls, StatementReadOwner, StatementWorkCounts,
    },
    engine_support::{
        increment_boundary_counter, increment_boundary_latency, increment_bounded_metric,
        REST_METRIC_OVERFLOW_LABEL,
    },
    error::OwnedNumericLiteralError,
    memory::retained,
    request::{ExplainPhase, QueryMemoryObservation},
    statement::OrderedJoinCounts,
    CassieError, DiagnosticError,
};

#[path = "results.rs"]
mod results;

fn should_retain_accounted_rows(values: &[Value], budget: usize) {
    // Arrange
    let controls = controls(budget);
    let observer = QueryMemoryObservation::new(controls.request_memory());
    // Act
    let rows = retain(&controls, values);
    // Assert
    assert_eq!(rows.as_slice(), values);
    assert_eq!(rows.accounted_bytes(), budget);
    assert_eq!(observer.current_and_peak_bytes(), (budget, budget));
    drop(rows);
    assert_eq!(observer.current_and_peak_bytes(), (0, budget));
    drop(controls);
    assert_eq!(observer.current_and_peak_bytes(), (0, 0));
}

fn should_share_counters_but_isolate_captured_state(owner: &StatementReadOwner) {
    // Arrange
    let original = controls(1024);
    original.with_statement_state(|slot| *slot = Some(Box::new(1_usize)));
    original.with_typed_predicate_state(|slot| *slot = Some(Box::new(2_usize)));
    // Act
    let (captured, counts) = snapshot(&original, owner);
    // Assert
    assert!(captured
        .statement_read_owner()
        .expect("bound read")
        .ptr_eq(owner));
    assert_eq!(
        counts,
        StatementWorkCounts {
            data_reads: 128,
            data_writes: 1,
            temp_writes: 1,
            candidates: 128,
            results: 8
        }
    );
    assert_eq!(original.statement_work().counts(), counts);
    assert_eq!(captured.order_proof(), Some((128, "index")));
    assert!(captured.column_vector_top_k_executed());
    assert_eq!(captured.ordered_join_counts().expect("join").joined_rows, 8);
    assert!(captured.with_statement_state(|slot| slot.is_none()));
    assert!(captured.with_typed_predicate_state(|slot| slot.is_none()));
    assert!(original.with_statement_state(|slot| slot.is_some()));
}

fn should_limit_distinct_metric_labels(labels: &[String]) {
    // Arrange
    let expected = 256;
    // Act
    let (metrics, count, latency) = metrics(labels);
    // Assert
    assert_eq!(metrics.len(), expected + 1);
    assert_eq!(metrics["label-0"], 1);
    assert_eq!(metrics[REST_METRIC_OVERFLOW_LABEL], 256);
    assert_eq!(count["query"], 512);
    assert_eq!(latency["query"], 1_024);
}

fn should_explain_only_the_refused_growth() {
    // Arrange
    let controls = controls(64);
    // Act
    let diagnostic = denied_explain(&controls);
    // Assert
    assert_eq!(diagnostic.sql_state, "54000");
    assert_eq!(diagnostic.message, "query memory budget exceeded: 65 > 64");
    assert_eq!(
        diagnostic.detail.as_deref(),
        Some(concat!(
            "EXPLAIN ANALYZE incomplete; phase=sort operator=sort join_side=unavailable ",
            "completed_input_rows=1 completed_output_rows=0 current_bytes=64 ",
            "request_peak_bytes=64 attempted_bytes=1 requested_total_bytes=65 limit_bytes=64"
        ))
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(controls.peak_query_memory_bytes(), 64);
}

fn should_hold_the_numeric_message_until_release(input: &str) -> usize {
    // Arrange
    let controls = controls(BUDGET);
    // Act
    let error = OwnedNumericLiteralError::syntax(input, &controls).expect("admit diagnostic");
    // Assert
    assert_eq!(error.sqlstate(), "22P02");
    assert_eq!(
        error.message(),
        format!("invalid input syntax for type numeric: \"{input}\"")
    );
    let live = controls.current_query_memory_bytes();
    assert!(live >= error.message().len());
    drop(error);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    live
}

#[path = "cache.rs"]
mod cache;
#[path = "cache_fixture.rs"]
mod cache_fixture;

const BUDGET: usize = 8 * 1024 * 1024;
const ROWS: usize = 128;

fn controls(bytes: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 0,
            query_memory_budget_bytes: bytes,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

struct Sample {
    case: StressCase,
    started: Instant,
}

impl Sample {
    fn enabled(
        runner: &CassieStressRunner,
        name: &str,
        rows: usize,
        unit: OperationUnit,
    ) -> Option<Self> {
        let case = StressCase::new(name, rows.to_string()).runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Subsystem,
                rows,
                format!("tier2_subsystem_runtime/{rows}"),
            ),
            unit,
        );
        runner.is_enabled(&case).then(|| Self {
            case,
            started: Instant::now(),
        })
    }
    fn ready(self) -> StressCase {
        self.case.metadata(
            "setup_time_ns",
            self.started.elapsed().as_nanos().max(1).to_string(),
        )
    }
    fn batch<T>(
        self,
        runner: &mut CassieStressRunner,
        invocations: usize,
        controls: &QueryExecutionControls,
        expected_peak: usize,
        mut work: impl FnMut() -> T,
    ) {
        assert_eq!(controls.peak_query_memory_bytes(), 0);
        runner.measure_counted_batch_with_peak(
            self.ready(),
            invocations,
            || {
                drop(black_box(work()));
                1
            },
            || controls.peak_query_memory_bytes(),
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
        assert_eq!(controls.peak_query_memory_bytes(), expected_peak);
    }
}

fn retain(controls: &QueryExecutionControls, values: &[Value]) -> AccountedVec<Value> {
    let mut rows = AccountedVec::try_new(controls).expect("initial rows");
    for value in values {
        let charge = retained::value_clone_bytes(value).expect("bounded");
        rows.try_push_clone(value, charge).expect("clone fits");
    }
    rows
}

fn snapshot(
    original: &QueryExecutionControls,
    owner: &StatementReadOwner,
) -> (QueryExecutionControls, StatementWorkCounts) {
    let checkpoint = original.statement_work().counts();
    let observed = original.observe_ordered_join();
    let captured = observed.with_statement_read_owner(Some(owner.clone()));
    let input = captured.for_uncapped_input();
    for lane in 0..ROWS {
        input.check_interruption_at(lane).expect("scan active");
        input.statement_work().record_storage("data", false);
    }
    input.statement_work().record_search(ROWS, 8);
    input.statement_work().record_storage("temp", true);
    input.statement_work().record_storage("temp", false);
    input.statement_work().record_storage("data", true);
    input.record_order_proof(ROWS, "index");
    input.record_column_vector_top_k();
    input.record_ordered_join(OrderedJoinCounts {
        order_rows: ROWS,
        joined_rows: 8,
        ..OrderedJoinCounts::default()
    });
    let counts = original.statement_work().counts().since(checkpoint);
    (captured, counts)
}

type MetricMap = BTreeMap<String, u64>;

fn metrics(labels: &[String]) -> (MetricMap, MetricMap, MetricMap) {
    let mut metrics = MetricMap::new();
    let mut count = MetricMap::new();
    let mut latency = MetricMap::new();
    for label in labels {
        increment_bounded_metric(&mut metrics, label);
        increment_boundary_counter(&mut count, "Query");
        increment_boundary_latency(&mut latency, "QUERY", std::time::Duration::from_millis(2));
    }
    (metrics, count, latency)
}

fn denied_explain(controls: &QueryExecutionControls) -> DiagnosticError {
    let error = controls
        .with_partial_explain(true, |observed| {
            observed.with_explain_phase(ExplainPhase::Execution, None, || {
                observed.with_explain_phase(ExplainPhase::Sort, Some(1), || {
                    let mut lease = observed.reserve_query_memory(64)?;
                    lease.try_grow(1)
                })
            })
        })
        .expect_err("sort refused");
    let CassieError::Diagnostic(error) = error else {
        panic!("missing partial explain")
    };
    *error
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    results::run(runner);
    cache::run(runner);
    if let Some(sample) =
        Sample::enabled(runner, "runtime_accounted_rows", ROWS, OperationUnit::Batch)
    {
        let values: Vec<_> = (0..ROWS)
            .map(|i| {
                if i.is_multiple_of(2) {
                    Value::Null
                } else {
                    Value::String("text".into())
                }
            })
            .collect();
        let budget = ROWS * size_of::<Value>() + ROWS / 2 * 4;
        should_retain_accounted_rows(&values, budget);
        let measured = controls(budget);
        sample.batch(runner, 64, &measured, budget, || {
            retain(&measured, black_box(&values))
        });
    }
    if let Some(sample) = Sample::enabled(
        runner,
        "runtime_statement_snapshot",
        ROWS,
        OperationUnit::Batch,
    ) {
        let owner = StatementReadOwner::new(Arc::new(42_u64));
        should_share_counters_but_isolate_captured_state(&owner);
        let measured = controls(1024);
        runner.measure_counted_batch(sample.ready(), 128, || {
            black_box(snapshot(&measured, black_box(&owner)));
            1
        });
    }
    if let Some(sample) =
        Sample::enabled(runner, "runtime_metric_overflow", 512, OperationUnit::Batch)
    {
        let labels: Vec<_> = (0..512).map(|id| format!("label-{id}")).collect();
        should_limit_distinct_metric_labels(&labels);
        runner.measure_counted_batch(sample.ready(), 8, || {
            black_box(metrics(black_box(&labels)));
            1
        });
    }
    if let Some(sample) = Sample::enabled(runner, "runtime_explain_denied", 1, OperationUnit::Batch)
    {
        should_explain_only_the_refused_growth();
        let measured = controls(64);
        sample.batch(runner, 256, &measured, 64, || denied_explain(&measured));
    }
    if let Some(sample) = Sample::enabled(
        runner,
        "runtime_numeric_diagnostic",
        1,
        OperationUnit::Batch,
    ) {
        let invalid = "雪".repeat(2048);
        let peak = should_hold_the_numeric_message_until_release(&invalid);
        let measured = controls(BUDGET);
        sample.batch(runner, 128, &measured, peak, || {
            OwnedNumericLiteralError::syntax(black_box(&invalid), &measured)
                .expect("admit numeric diagnostic")
        });
    }
}

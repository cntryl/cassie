use std::mem::size_of;
use std::time::Instant;

use super::*;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;

fn window(select: &str) -> WindowFunctionCall {
    let parsed = crate::sql::parse_statement(select).expect("window SQL");
    let crate::sql::ast::QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    let SelectItem::WindowFunction { function, .. } =
        select.projection.into_iter().next().expect("projection")
    else {
        panic!("window");
    };
    function
}

fn controls(budget: usize, cancel: QueryCancellationHandle) -> QueryExecutionControls {
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: budget,
        query_timeout_ms: 0,
        ..CassieRuntimeLimits::default()
    };
    QueryExecutionControls::with_cancellation(&limits, Instant::now(), cancel)
}

fn context(controls: &QueryExecutionControls) -> WindowExecutionContext<'_> {
    static FUNCTIONS: std::sync::LazyLock<HashMap<String, FunctionMeta>> =
        std::sync::LazyLock::new(HashMap::new);
    WindowExecutionContext {
        params: &[],
        search_context: None,
        user_functions: &FUNCTIONS,
        session: None,
        controls,
        evaluate: None,
        output_memory: None,
    }
}

#[test]
fn should_admit_overlapping_scalar_partition_slots_at_the_exact_boundary() {
    // Arrange
    let function = window("SELECT row_number() OVER ()");
    let rows: Vec<_> = (0..5)
        .map(|_| BatchRow::from_projected_values(Vec::new()))
        .collect();
    let baseline = controls(64 * 1024, QueryCancellationHandle::new());
    let original =
        partition_window_rows(&rows[..4], &function, &context(&baseline)).expect("four rows fit");
    let original_bytes = baseline.current_query_memory_bytes();
    drop(original);
    let boundary = original_bytes + size_of::<[usize; 8]>();

    for (budget, accepted) in [(boundary - 1, false), (boundary, true)] {
        let controls = controls(budget, QueryCancellationHandle::new());
        // Act
        let result = partition_window_rows(&rows, &function, &context(&controls));
        // Assert
        if accepted {
            let partitions = result.expect("both membership directories fit");
            assert_eq!(partitions.len(), 1);
            assert_eq!(controls.peak_query_memory_bytes(), boundary);
            assert_eq!(
                controls.current_query_memory_bytes(),
                original_bytes + 4 * size_of::<usize>(),
            );
            drop(partitions);
        } else {
            assert!(matches!(
                result,
                Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
            ));
        }
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_retain_wide_computed_partition_keys_with_exact_window_values() {
    // Arrange
    let function = window("SELECT row_number() OVER (PARTITION BY label || '_key' ORDER BY id)");
    let rows = |width: usize| {
        [("a", 2), ("b", 1), ("a", 1), ("c", 1)]
            .into_iter()
            .map(|(label, id)| {
                BatchRow::new(vec![
                    ("label".into(), Value::String(label.repeat(width))),
                    ("id".into(), Value::Int64(id)),
                ])
            })
            .collect::<Vec<_>>()
    };
    let small = controls(64 * 1024, QueryCancellationHandle::new());
    let small_rows = rows(1);
    let short =
        partition_window_rows(&small_rows, &function, &context(&small)).expect("short keys");
    let short_bytes = small.current_query_memory_bytes();
    drop(short);
    let large_rows = rows(256);
    let large = controls(64 * 1024, QueryCancellationHandle::new());
    let context = context(&large);

    // Act
    let mut partitions =
        partition_window_rows(&large_rows, &function, &context).expect("wide keys");
    let retained = large.current_query_memory_bytes();
    let (values, values_memory) = evaluate_window_values(
        &large_rows,
        &function,
        "row_number",
        &mut partitions,
        None,
        &context,
    )
    .expect("exact row numbers");

    // Assert
    assert_eq!(partitions.len(), 3);
    assert!(retained >= short_bytes + 3 * 255);
    assert_eq!(
        values,
        [
            Value::Int64(2),
            Value::Int64(1),
            Value::Int64(1),
            Value::Int64(1)
        ]
    );
    drop(values);
    drop(values_memory);
    drop(partitions);
    assert_eq!(large.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_scalar_partitions_when_key_evaluation_observes_cancellation() {
    // Arrange
    let function = window("SELECT row_number() OVER (PARTITION BY k)");
    let rows = [
        BatchRow::new(vec![("k".into(), Value::Int64(1))]),
        BatchRow::new(vec![("k".into(), Value::Int64(2))]),
    ];
    let cancel = QueryCancellationHandle::new();
    let controls = controls(64 * 1024, cancel.clone());
    let base = context(&controls);
    let visits = std::cell::Cell::new(0);
    let owned =
        |row: &BatchRow, expr: &crate::sql::ast::Expr, _memory: &filter::EvaluationMemory| {
            visits.set(visits.get() + 1);
            if visits.get() == 2 {
                cancel.cancel();
            }
            evaluate_window_expr(row, expr, &base)
        };
    let evaluate = PhaseEvaluators {
        ordinary: &|row, expr| evaluate_window_expr(row, expr, &base),
        owned: &owned,
    };
    let context = WindowExecutionContext {
        evaluate: Some(&evaluate),
        ..base
    };

    // Act
    let result = partition_window_rows(&rows, &function, &context);

    // Assert
    assert!(matches!(result, Err(QueryError::General(ref message)) if message == "query canceled"));
    assert_eq!(visits.get(), 2);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

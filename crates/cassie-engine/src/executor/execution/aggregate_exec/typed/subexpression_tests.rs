//! Shared aggregate expressions preserve filtered demand and scalar results.
use super::*;
use crate::config::CassieRuntimeLimits;
use crate::executor::typed_batch::TypedBatch;
use std::time::Instant;

fn fixture() -> (Cassie, CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE expression_rows (kind TEXT, denom BIGINT, n BIGINT)",
        "INSERT INTO expression_rows VALUES \
            ('credit', 2, 2), ('debit', 0, NULL), ('credit', NULL, NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture SQL");
    }
    (cassie, session)
}

fn typed(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<Vec<Value>, String> {
    let statement = crate::sql::parse_statement(sql).expect("statement");
    let plan = super::super::super::build_logical_plan_in_session(
        cassie,
        Some(session),
        &statement,
    )
    .expect("plan");
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    let output = try_execute(cassie, Some(session), &plan, &[], &controls)
        .map(|output| {
            output
                .expect("selected typed aggregate path")
                .into_iter()
                .next()
                .expect("aggregate row")
                .entries()
                .iter()
                .map(|(_, value)| value.clone())
                .collect()
        })
        .map_err(|error| error.to_string());
    assert_eq!(controls.current_query_memory_bytes(), 0);
    output
}

fn direct_batch(
    schema: &[(&str, DataType)],
    columns: &[Vec<Value>],
) -> (TypedBatch, QueryExecutionControls) {
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let schema = schema
        .iter()
        .map(|(name, data_type)| ((*name).to_owned(), data_type.clone()))
        .collect::<Vec<_>>();
    let domain = columns.first().map_or(0, |values| values.len());
    let batch =
        TypedBatch::from_columns(&controls, &schema, columns, domain, None).expect("typed input");
    (batch, controls)
}

fn direct_spec(name: &str, expression: &str, filter: Option<&str>) -> Spec {
    Spec {
        column: None,
        name: name.to_owned(),
        state: State::new(name).expect("aggregate state"),
        merge_safe: false,
        distinct: None,
        filter: filter.map(|filter| crate::sql::parse_expression(filter).expect("filter")),
        expression: Some(crate::sql::parse_expression(expression).expect("expression")),
    }
}

fn direct_column_distinct_spec(controls: &QueryExecutionControls) -> Spec {
    Spec {
        column: Some(0),
        name: "count".to_owned(),
        state: State::new("count").expect("aggregate state"),
        merge_safe: false,
        distinct: Some(Distinct::new(controls).expect("distinct state")),
        filter: None,
        expression: None,
    }
}

fn finish_spec(spec: &mut Spec) -> Value {
    let replacement = State::new(&spec.name).expect("aggregate state");
    std::mem::replace(&mut spec.state, replacement)
        .finish()
        .expect("aggregate result")
}

#[test]
fn should_count_chunked_expression_evaluation_and_exact_argument_cache_hits() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("n", DataType::BigInt)],
        &[vec![Value::Int64(1), Value::Int64(2), Value::Int64(3)]],
    );
    let mut specs = vec![
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated argument scratch");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("first aggregate");
    let first = reuse.counters();
    consume_spec(&mut specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("second aggregate");
    let second = reuse.counters();

    // Assert
    assert_eq!(first.evaluated_lanes, 3);
    assert_eq!(first.chunked_lanes, 3);
    assert_eq!(first.memo_misses, 3);
    assert_eq!(second.evaluated_lanes, first.evaluated_lanes);
    assert_eq!(second.memo_hits, 3);
    assert_eq!(
        finish_spec(&mut specs[0]),
        Value::Int64(9)
    );
    assert_eq!(
        finish_spec(&mut specs[1]),
        Value::Int64(3)
    );
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_retry_chunk_evaluation_when_optional_cache_admission_blocks_kernel_scratch() {
    // Arrange
    let (batch, _batch_controls) = direct_batch(
        &[("n", DataType::BigInt)],
        &[vec![Value::Int64(1), Value::Int64(2), Value::Int64(3)]],
    );
    let mut specs = vec![
        direct_spec("sum", "n + 2", None),
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];
    let expression = crate::sql::parse_expression("n + 2").expect("expression");
    let calibration_controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let calibration_reuse = ExpressionReuse::new(&batch, &specs, &[], &calibration_controls)
        .expect("batch position")
        .expect("calibration cache");
    let cache_admission = calibration_reuse.admitted_bytes_for_test();
    let cache_retained = calibration_controls.current_query_memory_bytes();
    let kernel_scratch = TypedBatch::integer_kernel_scratch_bytes(&expression)
        .expect("chunk kernel scratch");
    drop(calibration_reuse);
    let budget = cache_admission.max(kernel_scratch);
    assert!(cache_retained.saturating_add(kernel_scratch) > budget);
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: budget,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("optional cache fits its budget alone");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("the existing chunk evaluator must retry after cache refusal");

    // Assert
    assert!(!reuse.is_enabled());
    assert_eq!(finish_spec(&mut specs[0]), Value::Int64(12));
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_optional_cache_before_volatile_projection_without_replay() {
    // Arrange
    let rows = (0..256).map(|value| Value::Int64(value + 1)).collect();
    let (batch, _batch_controls) = direct_batch(&[("n", DataType::BigInt)], &[rows]);
    let repeated = direct_spec("sum", "n + 1", None);
    let cache_specs = vec![
        repeated,
        direct_spec("count", "n + 1", None),
        direct_spec("sum", "n + 2", None),
        direct_spec("count", "n + 2", None),
    ];
    let cache_controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let cache = ExpressionReuse::new(&batch, &cache_specs, &[], &cache_controls)
        .expect("batch position")
        .expect("optional cache");
    let cache_bytes = cache_controls.current_query_memory_bytes();
    let cache_admission = cache.admitted_bytes_for_test();
    drop(cache);

    let expression = crate::sql::parse_expression("random()").expect("volatile expression");
    let projection = [SelectItem::Expr {
        expr: expression,
        alias: None,
    }];
    let projection_controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    TypedBatch::reset_projection_probe_for_test();
    let projected = batch
        .project(
            &projection_controls,
            &projection,
            &[],
            &std::collections::HashMap::new(),
            None,
        )
        .expect("baseline projection");
    let baseline_peak = projection_controls.peak_query_memory_bytes();
    let pre_column = TypedBatch::projection_pre_column_bytes_for_test();
    let baseline_evaluations = TypedBatch::projected_expression_evaluations_for_test();
    let evaluation_peak = TypedBatch::projected_expression_evaluation_peak_for_test();
    assert_eq!(baseline_evaluations, batch.len());
    drop(projected);

    let budget = cache_bytes.saturating_add(evaluation_peak);
    assert!(cache_bytes > 0);
    assert!(baseline_peak > pre_column);
    assert!(baseline_peak > evaluation_peak);
    assert!(budget >= baseline_peak);
    assert!(cache_bytes.saturating_add(baseline_peak) > budget);
    assert!(budget >= cache_admission);
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: budget,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let mut specs = cache_specs;
    specs.push(direct_spec("count", "random()", None));
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("cache fits before projected aggregate");
    assert_eq!(controls.current_query_memory_bytes(), cache_bytes);
    TypedBatch::reset_projection_probe_for_test();

    // Act
    consume_spec(&mut specs[4], &batch, &[], &controls, Some(&mut reuse))
        .expect("projection must run after releasing optional cache scratch");
    let projected_evaluations = TypedBatch::projected_expression_evaluations_for_test();

    // Assert
    assert!(!reuse.is_enabled());
    assert_eq!(projected_evaluations, batch.len());
    let row_count = i64::try_from(batch.len()).expect("batch length fits aggregate count");
    assert_eq!(finish_spec(&mut specs[4]), Value::Int64(row_count));
    drop(specs);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_optional_cache_before_distinct_aggregate_state_growth() {
    // Arrange
    let (batch, _batch_controls) = direct_batch(
        &[("n", DataType::BigInt)],
        &[vec![
            Value::Int64(1),
            Value::Int64(2),
            Value::Int64(1),
            Value::Int64(3),
        ]],
    );
    let cache_specs = vec![
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];

    let distinct_calibration = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let mut calibrated_distinct = direct_column_distinct_spec(&distinct_calibration);
    let distinct_empty_bytes = distinct_calibration.current_query_memory_bytes();
    consume_spec(
        &mut calibrated_distinct,
        &batch,
        &[],
        &distinct_calibration,
        None,
    )
    .expect("baseline DISTINCT aggregate");
    let distinct_total_bytes = distinct_calibration.current_query_memory_bytes();
    assert!(distinct_total_bytes > distinct_empty_bytes);
    drop(calibrated_distinct);
    assert_eq!(distinct_calibration.current_query_memory_bytes(), 0);

    let cache_calibration = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let cache = ExpressionReuse::new(&batch, &cache_specs, &[], &cache_calibration)
        .expect("batch position")
        .expect("repeated aggregate argument");
    let cache_bytes = cache_calibration.current_query_memory_bytes();
    let cache_admission = cache.admitted_bytes_for_test();
    drop(cache);

    let initial_cache_and_state = cache_admission.saturating_add(distinct_empty_bytes);
    let budget = distinct_total_bytes.max(initial_cache_and_state);
    assert!(cache_bytes > 0);
    assert!(budget < cache_bytes.saturating_add(distinct_total_bytes));
    assert!(budget >= initial_cache_and_state);
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: budget,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let mut distinct = direct_column_distinct_spec(&controls);
    let mut reuse = ExpressionReuse::new(&batch, &cache_specs, &[], &controls)
        .expect("batch position")
        .expect("full cache admission fits before DISTINCT growth");
    assert!(reuse.is_enabled());
    assert_eq!(
        controls.current_query_memory_bytes(),
        cache_bytes + distinct_empty_bytes
    );

    // Act
    consume_spec(&mut distinct, &batch, &[], &controls, Some(&mut reuse))
        .expect("DISTINCT state must fit after optional cache scratch is released");

    // Assert
    assert!(!reuse.is_enabled());
    assert_eq!(finish_spec(&mut distinct), Value::Int64(3));
    drop(distinct);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reuse_dictionary_comparison_results_after_native_table_evaluation() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("kind", DataType::Text)],
        &[
            [
                "credit", "debit", "credit", "debit", "credit", "debit", "credit", "debit",
            ]
                .into_iter()
                .map(|kind| Value::String(kind.to_owned()))
                .collect(),
        ],
    );
    let expression = crate::sql::parse_expression("kind = 'credit'").expect("expression");
    assert!(batch.native_uses_dictionary_table(&expression, &[]));
    let mut specs = vec![
        direct_spec("bool_and", "kind = 'credit'", None),
        direct_spec("bool_or", "kind = 'credit'", None),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated dictionary comparison");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("first dictionary aggregate");
    let first = reuse.counters();
    consume_spec(&mut specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("second dictionary aggregate");
    let second = reuse.counters();

    // Assert
    assert_eq!(first.evaluated_lanes, 8);
    assert_eq!(first.native_lanes, 8);
    assert_eq!(first.memo_misses, 8);
    assert_eq!(second.evaluated_lanes, first.evaluated_lanes);
    assert_eq!(second.memo_hits, 8);
    assert_eq!(
        finish_spec(&mut specs[0]),
        Value::Bool(false)
    );
    assert_eq!(
        finish_spec(&mut specs[1]),
        Value::Bool(true)
    );
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_source_positions_and_full_evaluation_for_distinct_and_overlapping_filters() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("kind", DataType::Text), ("n", DataType::BigInt)],
        &[
            vec![
                Value::String("a".to_owned()),
                Value::String("b".to_owned()),
                Value::String("c".to_owned()),
            ],
            vec![Value::Int64(4), Value::Int64(1), Value::Int64(7)],
        ],
    );
    let expression = "n + 1";
    let mut specs = vec![
        direct_spec("sum", expression, Some("kind = 'a'")),
        direct_spec("sum", expression, Some("kind = 'b'")),
        direct_spec("sum", expression, Some("kind = 'a' OR kind = 'b'")),
        direct_spec("sum", expression, Some("kind = 'b' OR kind = 'c'")),
        direct_spec("sum", expression, Some("kind = 'b' OR kind = 'c'")),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated argument scratch");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse)).expect("filter a");
    consume_spec(&mut specs[1], &batch, &[], &controls, Some(&mut reuse)).expect("filter b");
    let after_distinct_masks = reuse.counters();
    consume_spec(&mut specs[2], &batch, &[], &controls, Some(&mut reuse)).expect("filter a or b");
    let after_full_coverage = reuse.counters();
    consume_spec(&mut specs[3], &batch, &[], &controls, Some(&mut reuse)).expect("filter b or c");
    let after_partial_coverage = reuse.counters();
    consume_spec(&mut specs[4], &batch, &[], &controls, Some(&mut reuse)).expect("repeat b or c");
    let after_repeated_coverage = reuse.counters();

    // Assert
    assert_eq!(after_distinct_masks.evaluated_lanes, 2);
    assert_eq!(after_distinct_masks.memo_misses, 2);
    assert_eq!(after_full_coverage.evaluated_lanes, 2);
    assert_eq!(after_full_coverage.memo_hits, 2);
    assert_eq!(after_partial_coverage.evaluated_lanes, 4);
    assert_eq!(after_partial_coverage.memo_misses, 3);
    assert_eq!(after_repeated_coverage.evaluated_lanes, 4);
    assert_eq!(after_repeated_coverage.memo_hits, 4);
    assert_eq!(
        specs
            .iter_mut()
            .map(finish_spec)
            .collect::<Vec<_>>(),
        [
            Value::Int64(5),
            Value::Int64(2),
            Value::Int64(7),
            Value::Int64(10),
            Value::Int64(10),
        ]
    );
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reuse_exact_case_results_while_preserving_and_or_short_circuiting() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("denom", DataType::BigInt)],
        &[vec![Value::Int64(0), Value::Int64(10)]],
    );
    let or_expression = "CASE WHEN denom = 0 OR 10 / denom > 1 THEN 1 ELSE 0 END";
    let and_expression = "CASE WHEN denom <> 0 AND 10 / denom > 1 THEN 1 ELSE 0 END";
    let mut specs = vec![
        direct_spec("sum", or_expression, None),
        direct_spec("count", or_expression, None),
        direct_spec("sum", and_expression, None),
        direct_spec("count", and_expression, None),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated CASE arguments");
    let (or_specs, and_specs) = specs.split_at_mut(2);

    // Act
    consume_spec(&mut or_specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("OR short circuit");
    let after_or_evaluation = reuse.counters();
    consume_spec(&mut or_specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("reuse OR result");
    let after_or_reuse = reuse.counters();
    consume_spec(&mut and_specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("AND short circuit");
    let after_and_evaluation = reuse.counters();
    consume_spec(&mut and_specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("reuse AND result");
    let after_and_reuse = reuse.counters();

    // Assert
    assert_eq!(after_or_evaluation.evaluated_lanes, 2);
    assert_eq!(after_or_reuse.evaluated_lanes, 2);
    assert_eq!(after_or_reuse.memo_hits, 2);
    assert_eq!(after_and_evaluation.evaluated_lanes, 4);
    assert_eq!(after_and_reuse.evaluated_lanes, 4);
    assert_eq!(after_and_reuse.memo_hits, 4);
    assert_eq!(
        finish_spec(&mut or_specs[0]),
        Value::Int64(1)
    );
    assert_eq!(
        finish_spec(&mut or_specs[1]),
        Value::Int64(2)
    );
    assert_eq!(
        finish_spec(&mut and_specs[0]),
        Value::Int64(0)
    );
    assert_eq!(
        finish_spec(&mut and_specs[1]),
        Value::Int64(2)
    );
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reuse_shared_and_evaluate_unshared_aggregate_subexpressions() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(n + 1), AVG(n + 1), SUM(n + 2) FROM expression_rows",
    )
    .expect("typed aggregates");

    // Assert
    assert_eq!(values[0], Value::Int64(3));
    assert_eq!(values[1], Value::String("3.00000000000000000000".to_owned()));
    assert_eq!(values[2], Value::Int64(4));
}

#[test]
fn should_key_shared_expression_lanes_by_source_position_across_filter_masks() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(denom + 1) FILTER (WHERE kind = 'credit'), \
            SUM(denom + 1) FILTER (WHERE kind = 'debit') FROM expression_rows",
    )
    .expect("each aggregate must use its own source rows");

    // Assert
    assert_eq!(values, [Value::Int64(3), Value::Int64(1)]);
}

#[test]
fn should_not_evaluate_a_zero_divisor_excluded_by_aggregate_filter() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(10 / denom) FILTER (WHERE kind = 'credit') FROM expression_rows",
    )
    .expect("excluded debit row must remain undemanded");

    // Assert
    assert_eq!(values, [Value::Int64(5)]);
}

#[test]
fn should_preserve_case_short_circuiting_for_shared_erroring_aggregate_expressions() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(CASE WHEN denom <> 0 THEN 10 / denom ELSE NULL END), \
            COUNT(CASE WHEN denom <> 0 THEN 10 / denom ELSE NULL END) \
            FROM expression_rows",
    )
    .expect("CASE must skip the zero divisor and return NULL for NULL input");

    // Assert
    assert_eq!(values, [Value::Int64(5), Value::Int64(1)]);
}

#[test]
fn should_preserve_and_or_short_circuiting_for_shared_aggregate_subexpressions() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT COUNT(CASE WHEN denom = 0 OR 10 / denom > 1 THEN 1 END), \
            SUM(CASE WHEN denom = 0 OR 10 / denom > 1 THEN 1 ELSE 0 END) \
            FROM expression_rows",
    )
    .expect("OR must skip division for the zero divisor");

    // Assert
    assert_eq!(values, [Value::Int64(2), Value::Int64(2)]);
}

#[test]
fn should_preserve_null_and_overflow_results_for_shared_aggregate_expressions() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE expression_edges (n BIGINT)",
        "INSERT INTO expression_edges VALUES (2), (NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture SQL");
    }

    // Act
    let nulls = typed(
        &cassie,
        &session,
        "SELECT SUM(n + 1), COUNT(n + 1) FROM expression_edges",
    )
    .expect("NULL inputs must remain NULL");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO expression_edges VALUES (9223372036854775807)",
            vec![],
        )
        .expect("overflow row");
    let overflow = typed(
        &cassie,
        &session,
        "SELECT SUM(n + 1), AVG(n + 1) FROM expression_edges",
    );

    // Assert
    assert_eq!(nulls, [Value::Int64(3), Value::Int64(1)]);
    assert!(overflow.is_err());
}

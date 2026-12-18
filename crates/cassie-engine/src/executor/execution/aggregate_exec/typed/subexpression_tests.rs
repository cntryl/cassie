//! Shared aggregate expressions preserve filtered demand and scalar results.
mod sql_path_tests;

use super::*;
use crate::config::CassieRuntimeLimits;
use crate::executor::typed_batch::{ChunkVisit, TypedBatch};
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
    let output = match try_execute(cassie, Some(session), &plan, &[], &controls) {
        Ok(Some(output)) => Ok(output
            .into_iter()
            .next()
            .expect("aggregate row")
            .entries()
            .iter()
            .map(|(_, value)| value.clone())
            .collect()),
        Ok(None) => Err(format!(
            "typed aggregate path declined at {}",
            typed_decline_reason(cassie, &plan)
        )),
        Err(error) => Err(error.to_string()),
    };
    let aggregate_filters = plan
        .projection
        .iter()
        .filter_map(|item| match item {
            crate::sql::ast::SelectItem::Function { function, .. } => {
                function.filter.as_deref()
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let retained_filter_bytes = if aggregate_filters.is_empty() {
        0
    } else {
        let (batch, _batch_controls) = direct_batch(
            &[("kind", DataType::Text), ("denom", DataType::BigInt), ("n", DataType::BigInt)],
            &[
                vec![Value::String("credit".to_owned())],
                vec![Value::Int64(2)],
                vec![Value::Int64(2)],
            ],
        );
        let retained_bytes = retained_filter_expression_cache_bytes(&batch, &aggregate_filters);
        drop(batch);
        retained_bytes
    };
    assert_eq!(
        controls.current_query_memory_bytes(),
        retained_filter_bytes
    );
    output
}

fn typed_decline_reason(cassie: &Cassie, plan: &LogicalPlan) -> String {
    if !super::eligible(plan) {
        return "eligible(plan)".to_owned();
    }
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    let Some(floor) = crate::executor::batch::DEFAULT_BATCH_SIZE
        .checked_mul(std::mem::size_of::<Value>())
    else {
        return "typed aggregate memory floor overflow".to_owned();
    };
    if controls
        .query_memory_budget_bytes
        .saturating_sub(controls.current_query_memory_bytes())
        < floor
    {
        return "typed aggregate memory floor".to_owned();
    }
    let crate::sql::ast::QuerySource::Collection(collection) = &plan.source else {
        return "QuerySource::Collection".to_owned();
    };
    if crate::catalog::virtual_views::schema(collection).is_some()
        || cassie.catalog.get_view(collection).is_some()
        || !crate::executor::scan::uses_controlled_row_scan(cassie, collection)
    {
        return "view or controlled-row-scan guard".to_owned();
    }
    let Ok((schema, _memory)) = cassie
        .catalog
        .clone_schema_with_controls(collection, &controls)
    else {
        return "catalog schema lookup returned an error".to_owned();
    };
    let Some(schema) = schema else {
        return "catalog schema lookup returned None".to_owned();
    };
    match super::explain_shape(plan, &schema, &[], &controls) {
        Ok(super::PlanShape::Aggregate) => "prepare_specs".to_owned(),
        Ok(super::PlanShape::Expression) => "predicate preparation".to_owned(),
        Ok(super::PlanShape::Fields(_)) if !plan.group_by.is_empty() => {
            "grouped typed path preflight".to_owned()
        }
        Ok(super::PlanShape::Fields(_)) => "scan::TypedScanStream::open".to_owned(),
        Err(error) => format!("explain_shape returned {error}"),
    }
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
        filter: filter.map(|filter| crate::sql::parser::parse_expression(filter).expect("filter")),
        expression: Some(direct_expression(expression)),
    }
}

fn retained_filter_cache_bytes(batch: &TypedBatch, filters: &[&str]) -> usize {
    let expressions = filters
        .iter()
        .map(|filter| crate::sql::parser::parse_expression(filter).expect("filter"))
        .collect::<Vec<_>>();
    let expressions = expressions.iter().collect::<Vec<_>>();
    retained_filter_expression_cache_bytes(batch, &expressions)
}

fn retained_filter_expression_cache_bytes(batch: &TypedBatch, filters: &[&Expr]) -> usize {
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    for filter in filters {
        let filtered = predicate::filter_batch(batch, filter, &[], &controls)
            .expect("filter cache calibration");
        drop(filtered);
    }
    controls.current_query_memory_bytes()
}

pub(super) fn direct_expression(source: &str) -> Expr {
    let mut expression = crate::sql::parser::parse_expression(source).expect("expression");
    bind_test_integer_arithmetic(&mut expression);
    expression
}

fn bind_test_integer_arithmetic(expression: &mut Expr) {
    expression
        .try_visit_children_mut(|child| {
            bind_test_integer_arithmetic(child);
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("infallible expression walk");
    let Expr::Binary { op, .. } = expression else {
        return;
    };
    let operation = match op {
        crate::sql::ast::BinaryOp::Add => crate::types::IntegerOperation::Add,
        crate::sql::ast::BinaryOp::Sub => crate::types::IntegerOperation::Sub,
        crate::sql::ast::BinaryOp::Mul => crate::types::IntegerOperation::Mul,
        crate::sql::ast::BinaryOp::Div => crate::types::IntegerOperation::Div,
        crate::sql::ast::BinaryOp::Modulo => crate::types::IntegerOperation::Rem,
        _ => return,
    };
    *op = crate::sql::ast::BinaryOp::Integer {
        operation,
        width: crate::types::IntegerWidth::I64,
    };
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

fn direct_star_filter_spec(filter: &str) -> Spec {
    Spec {
        column: None,
        name: "count".to_owned(),
        state: State::new("count").expect("aggregate state"),
        merge_safe: false,
        distinct: None,
        filter: Some(crate::sql::parser::parse_expression(filter).expect("filter")),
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
        &[vec![Value::Int64(1), Value::Int64(3), Value::Int64(6)]],
    );
    let expression = direct_expression("n + 1");
    let mut saw_chunk = false;
    assert!(batch
        .visit_integer_chunks(&controls, &expression, &[], |visit| {
            saw_chunk |= matches!(visit, ChunkVisit::Chunk { .. });
            Ok(())
        })
        .expect("baseline integer chunk evaluation"));
    assert!(saw_chunk, "the integer fixture must exercise a vector chunk");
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
        Value::Int64(13)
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
        &[vec![Value::Int64(1), Value::Int64(3), Value::Int64(6)]],
    );
    let mut specs = vec![
        direct_spec("sum", "n + 2", None),
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];
    let expression = direct_expression("n + 2");
    let calibration_controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let calibration_reuse = ExpressionReuse::new(&batch, &specs, &[], &calibration_controls)
        .expect("batch position")
        .expect("calibration cache");
    let cache_admission = calibration_reuse.admitted_bytes_for_test();
    let cache_retained = calibration_controls.current_query_memory_bytes();
    let kernel_scratch_estimate = TypedBatch::integer_kernel_scratch_bytes(&expression)
        .expect("chunk kernel scratch estimate");
    let kernel_controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let mut calibration_visits = 0_usize;
    let mut calibration_chunks = 0_usize;
    assert!(batch
        .visit_integer_chunks(&kernel_controls, &expression, &[], |visit| {
            calibration_visits = calibration_visits.saturating_add(1);
            if matches!(visit, ChunkVisit::Chunk { .. }) {
                calibration_chunks = calibration_chunks.saturating_add(1);
            }
            Ok(())
        })
        .expect("baseline chunk evaluation"));
    let kernel_peak = kernel_controls.peak_query_memory_bytes();
    assert_eq!(kernel_controls.current_query_memory_bytes(), 0);
    assert!(calibration_visits > 0);
    assert!(
        calibration_chunks > 0,
        "calibration must exercise a vector chunk"
    );
    assert!(kernel_peak >= kernel_scratch_estimate);
    drop(calibration_reuse);
    let budget = cache_admission.max(kernel_peak);
    assert!(cache_retained.saturating_add(kernel_peak) > budget);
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
    assert_eq!(finish_spec(&mut specs[0]), Value::Int64(16));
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

    let expression = crate::sql::parser::parse_expression("random()").expect("volatile expression");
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
    let distinct_peak_bytes = distinct_calibration.peak_query_memory_bytes();
    assert!(distinct_total_bytes > distinct_empty_bytes);
    assert!(distinct_peak_bytes >= distinct_total_bytes);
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
    let budget = distinct_peak_bytes.max(initial_cache_and_state);
    assert!(cache_bytes > 0);
    assert!(budget >= distinct_peak_bytes);
    assert!(budget < cache_bytes.saturating_add(distinct_peak_bytes));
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
fn should_release_optional_cache_before_non_native_filter_without_replay() {
    // Arrange
    let filter_text = "lower(kind) = 'credit'";
    let pilot_batch = direct_batch(
        &[("kind", DataType::Text), ("n", DataType::BigInt)],
        &[
            vec![
                Value::String("credit".to_owned()),
                Value::String("debit".to_owned()),
            ],
            vec![Value::Int64(2), Value::Int64(9)],
        ],
    )
    .0;
    let cache_specs = vec![
        direct_star_filter_spec(filter_text),
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];
    let cache_calibration = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let cache = ExpressionReuse::new(&pilot_batch, &cache_specs, &[], &cache_calibration)
        .expect("batch position")
        .expect("repeated native argument scratch");
    let cache_bytes = cache_calibration.current_query_memory_bytes();
    let cache_admission = cache.admitted_bytes_for_test();
    drop(cache);
    drop(pilot_batch);

    let late_text_bytes = cache_admission.saturating_mul(4).saturating_add(4_096);
    let (batch, _batch_controls) = direct_batch(
        &[("kind", DataType::Text), ("n", DataType::BigInt)],
        &[
            vec![
                Value::String("credit".to_owned()),
                Value::String(format!("debit{}", "x".repeat(late_text_bytes))),
            ],
            vec![Value::Int64(2), Value::Int64(9)],
        ],
    );
    let filter = crate::sql::parser::parse_expression(filter_text).expect("filter");
    let filter_calibration = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    TypedBatch::reset_filter_probe_for_test();
    let filtered = predicate::filter_batch(&batch, &filter, &[], &filter_calibration)
        .expect("baseline scalar filter");
    let baseline_filter_peak = filter_calibration.peak_query_memory_bytes();
    let filter_evaluations = TypedBatch::filter_scalar_evaluations_for_test();
    let first_lane_peak = TypedBatch::filter_first_lane_peak_for_test();
    let later_lane_peak = TypedBatch::filter_last_lane_peak_for_test();
    assert_eq!(filter_evaluations, batch.len());
    assert_eq!(filtered.len(), 1);
    assert!(later_lane_peak > first_lane_peak);
    assert!(baseline_filter_peak >= later_lane_peak);
    drop(filtered);

    let baseline_controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let mut baseline_spec = direct_star_filter_spec(filter_text);
    TypedBatch::reset_filter_probe_for_test();
    consume_spec(&mut baseline_spec, &batch, &[], &baseline_controls, None)
        .expect("baseline aggregate FILTER");
    let baseline_consume_peak = baseline_controls.peak_query_memory_bytes();
    assert_eq!(
        finish_spec(&mut baseline_spec),
        Value::Int64(1)
    );
    assert_eq!(
        TypedBatch::filter_scalar_evaluations_for_test(),
        batch.len()
    );

    let budget = cache_admission
        .max(baseline_filter_peak)
        .max(baseline_consume_peak)
        .max(cache_bytes.saturating_add(first_lane_peak));
    assert!(cache_bytes > 0);
    assert!(budget >= cache_admission);
    assert!(budget >= baseline_filter_peak);
    assert!(budget >= baseline_consume_peak);
    assert!(cache_bytes.saturating_add(first_lane_peak) <= budget);
    assert!(cache_bytes.saturating_add(later_lane_peak) > budget);

    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: budget,
        ..CassieRuntimeLimits::default()
    };
    let refusal_controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let mut refusal_reuse = ExpressionReuse::new(
        &batch,
        &cache_specs,
        &[],
        &refusal_controls,
    )
    .expect("batch position")
    .expect("full cache admission fits before lane 0");
    assert!(refusal_reuse.is_enabled());
    assert_eq!(
        refusal_controls.current_query_memory_bytes(),
        cache_bytes
    );
    TypedBatch::reset_filter_probe_for_test();

    // The held-cache probe proves lane 0 can finish and lane 1 is refused.
    let refused = predicate::filter_batch(&batch, &filter, &[], &refusal_controls);
    let successful_before_release = TypedBatch::filter_scalar_evaluations_for_test();
    refusal_reuse.disable();
    TypedBatch::reset_filter_probe_for_test();
    let after_release = predicate::filter_batch(&batch, &filter, &[], &refusal_controls)
        .expect("baseline filter fits after cache release");
    let successful_after_release = TypedBatch::filter_scalar_evaluations_for_test();
    assert!(refused.as_ref().is_err_and(query_memory_refusal));
    assert_eq!(successful_before_release, 1);
    assert_eq!(after_release.len(), 1);
    assert_eq!(successful_after_release, batch.len());
    drop(after_release);
    drop(refusal_reuse);

    let actual_controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let mut specs = cache_specs;
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &actual_controls)
        .expect("batch position")
        .expect("cache admission fits before aggregate");
    assert!(reuse.is_enabled());
    TypedBatch::reset_filter_probe_for_test();

    // Act
    consume_spec(&mut specs[0], &batch, &[], &actual_controls, Some(&mut reuse))
        .expect("scalar FILTER must run once after cache release");
    let actual_evaluations = TypedBatch::filter_scalar_evaluations_for_test();

    // Assert
    assert!(!reuse.is_enabled());
    assert_eq!(actual_evaluations, batch.len());
    assert_eq!(finish_spec(&mut specs[0]), Value::Int64(1));
    drop(specs);
    drop(reuse);
    drop(batch);
}

#[test]
fn should_reuse_dictionary_comparison_results_after_native_table_evaluation() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("kind", DataType::Text)],
        &[
            [
                "credit", "debit", "credit", "debit", "credit", "debit", "credit", "debit",
                "credit", "debit", "credit", "debit", "credit", "debit", "credit", "debit",
            ]
                .into_iter()
                .map(|kind| Value::String(kind.to_owned()))
                .collect(),
        ],
    );
    let expression = crate::sql::parser::parse_expression("kind = 'credit'").expect("expression");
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
    assert_eq!(first.evaluated_lanes, 16);
    assert_eq!(first.native_lanes, 16);
    assert_eq!(first.memo_misses, 16);
    assert_eq!(second.evaluated_lanes, first.evaluated_lanes);
    assert_eq!(second.memo_hits, 16);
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
    let predicate_cache_bytes = retained_filter_cache_bytes(
        &batch,
        &[
            "kind = 'a'",
            "kind = 'b'",
            "kind = 'a' OR kind = 'b'",
            "kind = 'b' OR kind = 'c'",
        ],
    );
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
    drop(specs);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), predicate_cache_bytes);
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
fn should_preserve_filter_demand_for_shared_erroring_aggregate_arguments() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("kind", DataType::Text), ("denom", DataType::BigInt)],
        &[
            vec![
                Value::String("credit".to_owned()),
                Value::String("debit".to_owned()),
                Value::String("credit".to_owned()),
            ],
            vec![Value::Int64(2), Value::Int64(0), Value::Null],
        ],
    );
    let mut specs = vec![
        direct_spec("sum", "10 / denom", Some("kind = 'credit'")),
        direct_spec("count", "10 / denom", Some("kind = 'credit'")),
    ];
    let predicate_cache_bytes = retained_filter_cache_bytes(&batch, &["kind = 'credit'"]);
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated division argument");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("first filtered aggregate");
    let after_first = reuse.counters();
    consume_spec(&mut specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("reuse filtered aggregate");
    let after_second = reuse.counters();

    // Assert
    assert_eq!(after_first.evaluated_lanes, 2);
    assert_eq!(after_second.evaluated_lanes, 2);
    assert_eq!(after_second.memo_hits, 2);
    assert_eq!(finish_spec(&mut specs[0]), Value::Int64(5));
    assert_eq!(finish_spec(&mut specs[1]), Value::Int64(1));
    drop(specs);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), predicate_cache_bytes);
}

#[test]
fn should_preserve_case_demand_for_shared_erroring_aggregate_arguments() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("denom", DataType::BigInt)],
        &[vec![Value::Int64(2), Value::Int64(0), Value::Null]],
    );
    let expression = "CASE WHEN denom <> 0 THEN 10 / denom ELSE NULL END";
    let mut specs = vec![
        direct_spec("sum", expression, None),
        direct_spec("count", expression, None),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated CASE argument");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("CASE must skip the zero divisor");
    let after_first = reuse.counters();
    consume_spec(&mut specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("reuse CASE results");
    let after_second = reuse.counters();

    // Assert
    assert_eq!(after_first.evaluated_lanes, 3);
    assert_eq!(after_second.evaluated_lanes, 3);
    assert_eq!(after_second.memo_hits, 3);
    assert_eq!(finish_spec(&mut specs[0]), Value::Int64(5));
    assert_eq!(finish_spec(&mut specs[1]), Value::Int64(1));
    drop(specs);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_null_and_overflow_for_shared_integer_arguments() {
    // Arrange
    let (batch, controls) = direct_batch(
        &[("n", DataType::BigInt)],
        &[vec![Value::Int64(2), Value::Null]],
    );
    let mut specs = vec![
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated integer argument");

    // Act
    consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse))
        .expect("sum nullable values");
    let after_first = reuse.counters();
    consume_spec(&mut specs[1], &batch, &[], &controls, Some(&mut reuse))
        .expect("reuse nullable values");
    let after_second = reuse.counters();

    // Assert
    assert_eq!(after_first.evaluated_lanes, 2);
    assert_eq!(after_second.evaluated_lanes, 2);
    assert_eq!(after_second.memo_hits, 2);
    assert_eq!(finish_spec(&mut specs[0]), Value::Int64(3));
    assert_eq!(finish_spec(&mut specs[1]), Value::Int64(1));
    drop(specs);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);

    let (batch, controls) = direct_batch(
        &[("n", DataType::BigInt)],
        &[vec![Value::Int64(i64::MAX)]],
    );
    let mut specs = vec![
        direct_spec("sum", "n + 1", None),
        direct_spec("count", "n + 1", None),
    ];
    let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
        .expect("batch position")
        .expect("repeated overflow argument");

    // Act
    let overflow = consume_spec(&mut specs[0], &batch, &[], &controls, Some(&mut reuse));

    // Assert
    assert!(overflow.is_err());
    drop(specs);
    drop(reuse);
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

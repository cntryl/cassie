use super::{
    predicate, shared, Distinct, QueryError, QueryExecutionControls, Spec, State, TypedBatch,
};
use crate::config::CassieRuntimeLimits;
use crate::executor::typed_batch::{input_work, Column};
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, IntegerOperation, IntegerWidth, Value};
use cassie_core::request::RequestMemory;
use cassie_runtime::controls::QueryCancellationHandle;
use std::collections::HashMap;
use std::time::Instant;

fn controls(bytes: usize) -> QueryExecutionControls {
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: bytes,
        ..CassieRuntimeLimits::default()
    };
    QueryExecutionControls::from_limits(&limits, Instant::now())
}

fn batch(controls: &QueryExecutionControls) -> TypedBatch {
    TypedBatch::from_columns(
        controls,
        &[
            ("n".into(), DataType::BigInt),
            ("d".into(), DataType::BigInt),
            ("a".into(), DataType::Boolean),
            ("b".into(), DataType::Boolean),
        ],
        &[
            vec![
                Value::Int64(10),
                Value::Int64(1),
                Value::Int64(21),
                Value::Null,
                Value::Int64(4),
            ],
            vec![
                Value::Int64(2),
                Value::Int64(0),
                Value::Int64(3),
                Value::Int64(2),
                Value::Int64(0),
            ],
            vec![
                Value::Bool(true),
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(true),
                Value::Null,
            ],
            vec![
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(true),
            ],
        ],
        5,
        Some(&[2, 0, 1, 3, 4, 2]),
    )
    .expect("selected inputs")
}

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn binary(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn divide() -> Expr {
    binary(
        column("n"),
        BinaryOp::Integer {
            operation: IntegerOperation::Div,
            width: IntegerWidth::I64,
        },
        column("d"),
    )
}

fn positive(name: &str) -> Expr {
    binary(column(name), BinaryOp::Gt, Expr::IntegerLiteral(0))
}

fn guarded(condition: Expr, value: Expr) -> Expr {
    Expr::Case {
        operand: None,
        branches: vec![(condition, value)],
        else_expr: None,
    }
}

fn sum(expression: Expr, filter: Option<&str>) -> Spec {
    Spec {
        name: "sum".to_owned(),
        state: State::new("sum").expect("sum"),
        column: None,
        expression: Some(expression),
        distinct: None,
        merge_safe: false,
        filter: filter.map(column),
    }
}

fn fold(
    mut specs: Vec<Spec>,
    batch: &TypedBatch,
    controls: &QueryExecutionControls,
) -> Result<Vec<Value>, QueryError> {
    let scope = predicate::Scope {
        params: &[],
        session: None,
        functions: &HashMap::new(),
        search: None,
    };
    let before = controls.current_query_memory_bytes();
    input_work::take();
    let result = shared::consume(&mut specs, batch, scope, controls);
    if specs.iter().all(|spec| spec.distinct.is_none()) {
        assert_eq!(controls.current_query_memory_bytes(), before);
    }
    result?;
    specs.into_iter().map(|spec| spec.state.finish()).collect()
}

/// Refs #1864
#[test]
fn should_share_only_demanded_positions_across_overlapping_filter_masks() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let specs = vec![
        sum(divide(), Some("a")),
        sum(guarded(positive("d"), divide()), Some("b")),
    ];

    // Act
    let values = fold(specs, &input, &controls).expect("guarded division");
    let work = input_work::take();

    // Assert
    assert_eq!(values, [Value::Int64(19), Value::Int64(14)]);
    assert_eq!(work.arithmetic, 3);
}

/// Refs #1864
#[test]
fn should_keep_lazy_and_or_and_case_demand_when_a_divisor_is_zero() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let nonzero = positive("d");
    let comparison = binary(divide(), BinaryOp::Gt, Expr::IntegerLiteral(0));
    let and = binary(nonzero.clone(), BinaryOp::And, comparison.clone());
    let or = binary(
        Expr::Not {
            expr: Box::new(nonzero),
        },
        BinaryOp::Or,
        comparison,
    );
    let left = guarded(and, Expr::IntegerLiteral(1));
    let right = guarded(or, Expr::IntegerLiteral(2));
    let specs = vec![
        sum(left.clone(), None),
        sum(left, None),
        sum(right.clone(), None),
        sum(right, None),
    ];

    // Act
    let values = fold(specs, &input, &controls).expect("short-circuit");

    // Assert
    assert_eq!(
        values,
        [
            Value::Int64(3),
            Value::Int64(3),
            Value::Int64(10),
            Value::Int64(10)
        ]
    );
    assert_eq!(input_work::take().arithmetic, 6);
}

/// Refs #1864
#[test]
fn should_preserve_first_error_from_a_later_unmasked_input() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let specs = vec![
        sum(guarded(positive("d"), divide()), None),
        sum(divide(), None),
    ];

    // Act
    let error = fold(specs, &input, &controls).expect_err("unmasked divisor");

    // Assert
    assert_eq!(error.to_string(), "division by zero");
}

/// Refs #1864
#[test]
fn should_report_the_first_missed_lane_before_a_later_zero_divisor() {
    // Arrange
    let controls = controls(1 << 20);
    let input = TypedBatch::from_columns(
        &controls,
        &[
            ("n".into(), DataType::BigInt),
            ("d".into(), DataType::BigInt),
        ],
        &[
            vec![Value::Int64(i64::MIN), Value::Int64(1), Value::Int64(12)],
            vec![Value::Int64(-1), Value::Int64(0), Value::Int64(2)],
        ],
        3,
        None,
    )
    .expect("ordered errors");
    let specs = vec![
        sum(guarded(positive("d"), divide()), None),
        sum(divide(), None),
    ];

    // Act
    let error = fold(specs, &input, &controls).expect_err("first missed lane");

    // Assert
    assert_eq!(error.to_string(), "bigint out of range");
}

/// Refs #1864
#[test]
fn should_keep_incompatible_case_inputs_on_the_existing_count_path() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let expr = guarded(column("a"), column("b"));
    let mut specs = vec![sum(expr.clone(), None), sum(expr, None)];
    for spec in &mut specs {
        spec.state = State::new("count").expect("count");
    }

    // Act
    let values = fold(specs, &input, &controls).expect("projected boolean");

    // Assert
    assert_eq!(values, [Value::Int64(4), Value::Int64(4)]);
}

/// Refs #1864
#[test]
fn should_distinguish_nested_case_guards_with_different_tail_branches() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let nested = |otherwise| Expr::Case {
        operand: None,
        branches: vec![
            (column("a"), Expr::IntegerLiteral(1)),
            (column("b"), Expr::IntegerLiteral(otherwise)),
        ],
        else_expr: Some(Box::new(Expr::IntegerLiteral(0))),
    };
    let expr = |otherwise| {
        guarded(
            binary(nested(otherwise), BinaryOp::Eq, Expr::IntegerLiteral(1)),
            Expr::IntegerLiteral(1),
        )
    };
    let specs = vec![sum(expr(1), None), sum(expr(0), None)];

    // Act
    let values = fold(specs, &input, &controls).expect("nested guards");

    // Assert
    assert_eq!(values, [Value::Int64(5), Value::Int64(4)]);
}

/// Refs #1864
#[test]
fn should_keep_operand_order_and_width_in_the_shared_identity() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let subtract = |width| {
        binary(
            column("n"),
            BinaryOp::Integer {
                operation: IntegerOperation::Sub,
                width,
            },
            column("d"),
        )
    };
    let wide = TypedBatch::from_columns(
        &controls,
        &[
            ("n".into(), DataType::BigInt),
            ("d".into(), DataType::BigInt),
        ],
        &[
            vec![Value::Int64(32_770), Value::Int64(5), Value::Int64(6)],
            vec![Value::Int64(2), Value::Int64(1), Value::Int64(2)],
        ],
        3,
        None,
    )
    .expect("wide values");
    let reverse = binary(
        column("d"),
        BinaryOp::Integer {
            operation: IntegerOperation::Div,
            width: IntegerWidth::I64,
        },
        column("n"),
    );
    let specs = vec![
        sum(divide(), Some("a")),
        sum(reverse, Some("a")),
        sum(divide(), Some("a")),
    ];

    // Act
    let values = fold(specs, &input, &controls).expect("ordered operands");
    let error = fold(
        vec![
            sum(subtract(IntegerWidth::I64), None),
            sum(subtract(IntegerWidth::I16), None),
            sum(subtract(IntegerWidth::I64), None),
        ],
        &wide,
        &controls,
    )
    .expect_err("overflow");

    // Assert
    assert_eq!(
        values,
        [Value::Int64(19), Value::Int64(0), Value::Int64(19)]
    );
    assert_eq!(error.to_string(), "smallint out of range");
}

/// Refs #1864
#[test]
fn should_reuse_a_chunked_integer_pair_only_within_its_batch() {
    // Arrange
    let controls = controls(1 << 20);
    let expr = binary(
        column("n"),
        BinaryOp::Integer {
            operation: IntegerOperation::Sub,
            width: IntegerWidth::I64,
        },
        column("d"),
    );
    let mut specs = [sum(expr.clone(), None), sum(expr, None)];
    let functions = HashMap::new();
    let scope = predicate::Scope {
        params: &[],
        session: None,
        functions: &functions,
        search: None,
    };
    input_work::take();

    // Act
    for n in [10, 20] {
        let input = TypedBatch::from_columns(
            &controls,
            &[
                ("n".into(), DataType::BigInt),
                ("d".into(), DataType::BigInt),
            ],
            &[
                vec![Value::Int64(n), Value::Int64(5), Value::Int64(6)],
                vec![Value::Int64(2), Value::Int64(1), Value::Int64(2)],
            ],
            3,
            None,
        )
        .expect("integer inputs");
        shared::consume(&mut specs, &input, scope, &controls).expect("chunked folds");
    }
    let work = input_work::take();

    // Assert
    assert_eq!(
        specs.map(|spec| spec.state.finish().expect("sum")),
        [Value::Int64(42), Value::Int64(42)]
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(work.chunks, 2);
    assert_eq!(work.folds, 4);
    assert_eq!(work.arithmetic, 6);
}

/// Refs #1864
#[test]
fn should_keep_the_dictionary_table_for_a_repeated_case() {
    // Arrange
    let controls = controls(1 << 20);
    let entries = Column::from_distinct_values(
        &controls,
        &DataType::BigInt,
        &[Value::Int64(0), Value::Int64(1)],
    )
    .expect("stored dictionary entries");
    let codes = (0..16).map(|index| index % 2).collect::<Vec<_>>();
    let dictionary = entries
        .dictionary(&controls, &codes, &[true; 16])
        .expect("coded column");
    let input = TypedBatch::from_views(
        &controls,
        &[("k".into(), DataType::BigInt)],
        &[dictionary],
        16,
        None,
    )
    .expect("coded inputs");
    let expr = guarded(positive("k"), Expr::IntegerLiteral(1));
    let specs = vec![sum(expr.clone(), None), sum(expr, None)];

    // Act
    let values = fold(specs, &input, &controls).expect("dictionary CASE");
    let work = input_work::take();

    // Assert
    assert_eq!(values, [Value::Int64(8), Value::Int64(8)]);
    assert_eq!(work.tables, 1);
    assert_eq!(work.folds, 2);
    assert_eq!(work.cases, 16);
}

/// Refs #1864
#[test]
fn should_release_optional_scratch_before_distinct_work() {
    // Arrange
    let controls = controls(1 << 20);
    let input = batch(&controls);
    let mut distinct = sum(divide(), Some("a"));
    distinct.distinct = Some(Distinct::new(&controls).expect("distinct state"));
    let specs = vec![
        sum(divide(), Some("a")),
        sum(divide(), Some("a")),
        distinct,
        sum(divide(), Some("a")),
        sum(divide(), Some("a")),
    ];

    // Act
    let values = fold(specs, &input, &controls).expect("distinct fold");
    let work = input_work::take();

    // Assert
    assert_eq!(
        values,
        [
            Value::Int64(19),
            Value::Int64(19),
            Value::Int64(12),
            Value::Int64(19),
            Value::Int64(19)
        ]
    );
    assert_eq!(work.arithmetic, 10);
    drop(input);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_decline_optional_scratch_before_evaluating_under_the_original_peak() {
    // Arrange
    let reference = controls(1 << 20);
    let expr = guarded(positive("d"), divide());
    let input = batch(&reference);
    let one = fold(vec![sum(expr.clone(), None)], &input, &reference).expect("one pass");
    let peak = reference.peak_query_memory_bytes();
    let limited = controls(peak);
    let input = batch(&limited);

    // Act
    let values = fold(
        vec![sum(expr.clone(), None), sum(expr, None)],
        &input,
        &limited,
    )
    .expect("ordinary path fits");
    let work = input_work::take();

    // Assert
    assert_eq!(values, [one[0].clone(), one[0].clone()]);
    assert_eq!(work.arithmetic, 8);
    drop(input);
    assert_eq!(limited.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_charge_only_live_scratch_above_the_ordinary_fold_peak() {
    // Arrange
    let reference = controls(1 << 20);
    let input = batch(&reference);
    let expr = guarded(positive("d"), divide());
    let ordinary = fold(vec![sum(expr.clone(), None)], &input, &reference).expect("ordinary");
    let expected_peak =
        reference.peak_query_memory_bytes() + input.input_memo_bytes().expect("scratch size");
    let candidate = controls(1 << 20);
    let input = batch(&candidate);

    // Act
    let values = fold(
        vec![sum(expr.clone(), None), sum(expr, None)],
        &input,
        &candidate,
    )
    .expect("shared fold");
    let work = input_work::take();

    // Assert
    assert_eq!(values, [ordinary[0].clone(), ordinary[0].clone()]);
    assert_eq!(work.arithmetic, 3);
    assert_eq!(candidate.peak_query_memory_bytes(), expected_peak);
}

/// Refs #1864
#[test]
fn should_decline_under_shared_pressure_without_recording_an_admission_refusal() {
    // Arrange
    let reference = controls(1 << 20);
    let input = batch(&reference);
    let expr = guarded(positive("d"), divide());
    let ordinary = fold(vec![sum(expr.clone(), None)], &input, &reference).expect("ordinary");
    let peak = reference.peak_query_memory_bytes();
    let pool = RequestMemory::new(peak);
    let query = RequestMemory::with_shared_budget(1 << 20, &pool);
    let candidate = QueryExecutionControls::with_memory(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        QueryCancellationHandle::new(),
        query,
    );
    let input = batch(&candidate);

    // Act
    let values = fold(
        vec![sum(expr.clone(), None), sum(expr, None)],
        &input,
        &candidate,
    )
    .expect("ordinary path fits");
    let work = input_work::take();

    // Assert
    assert_eq!(values, [ordinary[0].clone(), ordinary[0].clone()]);
    assert_eq!(work.arithmetic, 8);
    assert_eq!(candidate.request_memory().budget_refusal_revision(), 0);
    assert_eq!(pool.peak_bytes(), peak);
    drop(input);
    assert_eq!(pool.current_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_share_a_star_report_subtraction_across_guards_and_the_total() {
    // Arrange
    let (cassie, session) = super::star_tests::ledger();
    let sql = "SELECT SUM(CASE WHEN a.kind = 'expense' THEN p.debit - p.credit ELSE 0 END), \
        SUM(CASE WHEN a.kind = 'asset' THEN p.debit - p.credit ELSE 0 END), \
        SUM(p.debit - p.credit) FROM postings p JOIN accounts a ON a.id = p.account_id";
    input_work::take();

    // Act
    let (rows, joins) = super::star_tests::answer(&cassie, &session, sql);
    let work = input_work::take();

    // Assert
    assert_eq!(
        rows,
        [vec![
            Value::Int64(250),
            Value::Int64(300),
            Value::Int64(-850)
        ]]
    );
    assert_eq!(joins, 0);
    assert_eq!(work.arithmetic, 6);
}

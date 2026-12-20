//! Integer range filters select exactly the TRUE lanes the scalar interpreter
//! selects, in one pass over the integer lanes.

use super::super::integer_filter;
use super::super::TypedBatch;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, Value};

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn int(value: i64) -> Expr {
    Expr::IntegerLiteral(value)
}

fn compare(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn between(low: i64, high: i64, negated: bool, symmetric: bool) -> Expr {
    Expr::Between {
        expr: Box::new(column("day")),
        low: Box::new(int(low)),
        high: Box::new(int(high)),
        negated,
        symmetric,
    }
}

fn and(left: Expr, right: Expr) -> Expr {
    compare(left, BinaryOp::And, right)
}

/// Lanes 0..6 hold day = [10, NULL, 20, 30, `i64::MIN`, `i64::MAX`] and
/// qty = [1, 2, 3, NULL, 5, 6].
fn batch(controls: &cassie_runtime::controls::QueryExecutionControls) -> TypedBatch {
    TypedBatch::from_columns(
        controls,
        &[
            ("day".to_owned(), DataType::BigInt),
            ("qty".to_owned(), DataType::Int),
        ],
        &[
            vec![
                Value::Int64(10),
                Value::Null,
                Value::Int64(20),
                Value::Int64(30),
                Value::Int64(i64::MIN),
                Value::Int64(i64::MAX),
            ],
            vec![
                Value::Int64(1),
                Value::Int64(2),
                Value::Int64(3),
                Value::Null,
                Value::Int64(5),
                Value::Int64(6),
            ],
        ],
        6,
        None,
    )
    .expect("integer source")
}

fn selected(batch: &TypedBatch, expression: &Expr) -> Vec<usize> {
    let controls = super::controls();
    let filtered = batch
        .filter(
            &controls,
            expression,
            &[],
            &std::collections::HashMap::new(),
            None,
        )
        .unwrap_or_else(|_| panic!("filter"));
    (0..filtered.len())
        .map(|lane| filtered.position(lane).expect("lane"))
        .collect()
}

#[test]
fn should_select_only_non_null_lanes_within_inclusive_between_bounds() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);

    // Act
    let lanes = selected(&source, &between(10, 20, false, false));

    // Assert
    assert_eq!(lanes, [0, 2]);
}

#[test]
fn should_select_not_between_without_nulls() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);

    // Act
    let lanes = selected(&source, &between(10, 20, true, false));

    // Assert
    assert_eq!(lanes, [3, 4, 5]);
}

#[test]
fn should_order_symmetric_between_bounds() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);

    // Act
    let symmetric = selected(&source, &between(20, 10, false, true));
    let asymmetric = selected(&source, &between(20, 10, false, false));

    // Assert
    assert_eq!(symmetric, [0, 2]);
    assert_eq!(asymmetric, Vec::<usize>::new());
}

#[test]
fn should_combine_comparisons_with_literals_on_either_side() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);
    let expression = and(
        compare(int(10), BinaryOp::Lt, column("day")),
        compare(column("qty"), BinaryOp::NotEq, int(6)),
    );

    // Act
    let lanes = selected(&source, &expression);

    // Assert
    assert_eq!(lanes, [2]);
}

#[test]
fn should_select_nothing_past_the_integer_range() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);

    // Act
    let above = selected(
        &source,
        &compare(column("day"), BinaryOp::Gt, int(i64::MAX)),
    );
    let below = selected(
        &source,
        &compare(column("day"), BinaryOp::Lt, int(i64::MIN)),
    );
    let at_max = selected(
        &source,
        &compare(column("day"), BinaryOp::Gte, int(i64::MAX)),
    );

    // Assert
    assert!(above.is_empty() && below.is_empty());
    assert_eq!(at_max, [5]);
}

#[test]
fn should_filter_within_an_existing_selection() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);
    let narrowed = source
        .filter(
            &controls,
            &compare(column("qty"), BinaryOp::Gte, int(3)),
            &[],
            &std::collections::HashMap::new(),
            None,
        )
        .unwrap_or_else(|_| panic!("first filter"));

    // Act
    let lanes = selected(&narrowed, &compare(column("day"), BinaryOp::Lte, int(20)));

    // Assert
    assert_eq!(lanes, [2, 4]);
}

#[test]
fn should_take_the_kernel_only_for_integer_range_predicates() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);
    let float = compare(column("day"), BinaryOp::Gt, Expr::NumberLiteral(2.5));
    let disjunction = compare(
        between(10, 20, false, false),
        BinaryOp::Or,
        between(30, 40, false, false),
    );

    // Act
    let eligible = integer_filter::compile(&source, &between(10, 20, false, false), &[]);
    let float_literal = integer_filter::compile(&source, &float, &[]);
    let or = integer_filter::compile(&source, &disjunction, &[]);
    let not = integer_filter::compile(
        &source,
        &Expr::Not {
            expr: Box::new(between(10, 20, false, false)),
        },
        &[],
    );

    // Assert
    assert!(eligible.is_some() && or.is_some());
    assert!(float_literal.is_none() && not.is_none());
}

#[test]
fn should_select_lanes_meeting_either_threshold_unless_unknown_on_both_sides() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);
    let expression = compare(
        compare(column("day"), BinaryOp::Gte, int(30)),
        BinaryOp::Or,
        compare(column("qty"), BinaryOp::Gte, int(5)),
    );

    // Act
    let lanes = selected(&source, &expression);

    // Assert
    assert_eq!(lanes, [3, 4, 5]);
}

#[test]
fn should_select_true_disjuncts_even_when_the_other_side_is_null() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);
    let expression = compare(
        compare(column("day"), BinaryOp::Eq, int(20)),
        BinaryOp::Or,
        compare(column("qty"), BinaryOp::Eq, int(2)),
    );

    // Act
    let lanes = selected(&source, &expression);

    // Assert
    assert_eq!(lanes, [1, 2]);
}

#[test]
fn should_nest_conjunctions_inside_disjunctions() {
    // Arrange
    let controls = super::controls();
    let source = batch(&controls);
    let expression = compare(
        and(
            between(10, 20, false, false),
            compare(column("qty"), BinaryOp::Lt, int(3)),
        ),
        BinaryOp::Or,
        compare(column("day"), BinaryOp::Eq, int(i64::MAX)),
    );

    // Act
    let lanes = selected(&source, &expression);

    // Assert
    assert_eq!(lanes, [0, 5]);
}

#[test]
fn should_select_over_columns_without_nulls_like_columns_with_nulls() {
    // Arrange
    let controls = super::controls();
    let source = TypedBatch::from_columns(
        &controls,
        &[
            ("day".to_owned(), DataType::BigInt),
            ("qty".to_owned(), DataType::Int),
        ],
        &[
            (0..8).map(|lane| Value::Int64(lane * 10)).collect(),
            (0..8).map(Value::Int64).collect(),
        ],
        8,
        None,
    )
    .expect("integer source");
    let single = compare(column("day"), BinaryOp::NotEq, int(30));
    let either = compare(
        compare(column("day"), BinaryOp::Gte, int(60)),
        BinaryOp::Or,
        compare(column("qty"), BinaryOp::Lt, int(2)),
    );

    // Act
    let single_lanes = selected(&source, &single);
    let either_lanes = selected(&source, &either);

    // Assert
    assert_eq!(single_lanes, [0, 1, 2, 4, 5, 6, 7]);
    assert_eq!(either_lanes, [0, 1, 6, 7]);
}

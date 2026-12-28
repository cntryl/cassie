use super::super::capability::Capability;
use super::super::{capability, operations, TypedBatch};
use crate::config::CassieRuntimeLimits;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, Value};
use cassie_core::types::{IntegerOperation, IntegerWidth};
use cassie_runtime::controls::QueryExecutionControls;
use std::collections::HashMap;
use std::time::Instant;

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn text(value: &str) -> Expr {
    Expr::StringLiteral(value.to_owned())
}

fn binary(left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn integer(operation: IntegerOperation, width: IntegerWidth, left: Expr, right: Expr) -> Expr {
    binary(left, BinaryOp::Integer { operation, width }, right)
}

fn case(branches: Vec<(Expr, Expr)>, else_expr: Option<Expr>) -> Expr {
    Expr::Case {
        operand: None,
        branches,
        else_expr: else_expr.map(Box::new),
    }
}

fn list(expr: Expr, values: Vec<Expr>, negated: bool) -> Expr {
    Expr::InList {
        expr: Box::new(expr),
        values,
        negated,
    }
}

pub(super) fn expressions() -> Vec<Expr> {
    use IntegerOperation::{Add, Mul, Sub};
    use IntegerWidth::{I32, I64};
    let revenue = || binary(column("t"), BinaryOp::Eq, text("revenue"));
    vec![
        integer(Sub, I64, column("i"), column("j")),
        integer(Add, I32, column("i"), Expr::IntegerLiteral(1)),
        integer(Mul, I32, column("i"), column("i")),
        case(
            vec![(
                revenue(),
                integer(Sub, I32, column("i"), Expr::IntegerLiteral(0)),
            )],
            Some(Expr::IntegerLiteral(0)),
        ),
        case(vec![(revenue(), column("i"))], None),
        case(
            vec![
                (
                    binary(column("i"), BinaryOp::Gt, Expr::IntegerLiteral(0)),
                    Expr::IntegerLiteral(1),
                ),
                (
                    binary(column("t"), BinaryOp::Eq, text("expense")),
                    Expr::IntegerLiteral(2),
                ),
            ],
            None,
        ),
        revenue(),
        binary(column("t"), BinaryOp::NotEq, text("revenue")),
        binary(column("t"), BinaryOp::Eq, text("2025-01-01T00:00:00")),
        list(column("t"), vec![text("revenue"), text("expense")], false),
        list(column("t"), vec![text("revenue")], true),
        list(
            column("i"),
            vec![Expr::IntegerLiteral(5), Expr::IntegerLiteral(0)],
            false,
        ),
        list(column("i"), vec![Expr::IntegerLiteral(5)], true),
    ]
}

#[test]
fn should_answer_every_admitted_native_form_like_the_scalar_evaluator() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let functions = HashMap::new();
    let params = [];
    let environment = super::super::scalar::Environment {
        controls: &controls,
        params: &params,
        functions: &functions,
        session: None,
        search: None,
    };
    let batch = TypedBatch::from_columns(
        &controls,
        &[
            ("i".into(), DataType::Int),
            ("j".into(), DataType::BigInt),
            ("t".into(), DataType::Text),
        ],
        &[
            vec![
                Value::Int64(5),
                Value::Int64(-3),
                Value::Null,
                Value::Int64(i64::from(i32::MAX)),
                Value::Int64(0),
            ],
            vec![
                Value::Int64(2),
                Value::Null,
                Value::Int64(7),
                Value::Int64(1),
                Value::Int64(i64::MIN),
            ],
            vec![
                Value::String("revenue".to_owned()),
                Value::String("expense".to_owned()),
                Value::Null,
                Value::String("2025-01-01 00:00:00".to_owned()),
                Value::String("Revenue".to_owned()),
            ],
        ],
        5,
        None,
    )
    .expect("mixed columns");

    for expression in expressions() {
        // Act
        let capability = capability::expression(&expression, batch.schema(), &params);
        let lanes = (0..batch.len())
            .map(|lane| {
                let native = operations::native_value(&batch, lane, &expression, &params)
                    .map(super::super::Cell::to_owned)
                    .map_err(|error| error.to_string());
                let scalar = environment
                    .evaluate(&batch, lane, &expression)
                    .map(|value| value.get().clone())
                    .map_err(|error| error.to_string());
                (native, scalar)
            })
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(capability, Capability::NativeTyped);
        for (native, scalar) in lanes {
            assert_eq!(native, scalar);
        }
    }
}

#[test]
fn should_skip_the_right_operand_once_the_left_decides_a_logical_operator() {
    // Arrange
    use IntegerOperation::Div;
    use IntegerWidth::I32;
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let functions = HashMap::new();
    let params = [];
    let environment = super::super::scalar::Environment {
        controls: &controls,
        params: &params,
        functions: &functions,
        session: None,
        search: None,
    };
    let batch = TypedBatch::from_columns(
        &controls,
        &[("i".into(), DataType::Int)],
        &[vec![Value::Int64(0), Value::Int64(4), Value::Null]],
        3,
        None,
    )
    .expect("integer column");
    let divides = || {
        binary(
            integer(Div, I32, Expr::IntegerLiteral(100), column("i")),
            BinaryOp::Gt,
            Expr::IntegerLiteral(1),
        )
    };
    let expressions = [
        binary(
            binary(column("i"), BinaryOp::NotEq, Expr::IntegerLiteral(0)),
            BinaryOp::And,
            divides(),
        ),
        binary(
            binary(column("i"), BinaryOp::Eq, Expr::IntegerLiteral(0)),
            BinaryOp::Or,
            divides(),
        ),
    ];

    for expression in expressions {
        // Act
        let capability = capability::expression(&expression, batch.schema(), &params);
        let lanes = (0..batch.len())
            .map(|lane| {
                let native = operations::native_value(&batch, lane, &expression, &params)
                    .map(super::super::Cell::to_owned)
                    .map_err(|error| error.to_string());
                let scalar = environment
                    .evaluate(&batch, lane, &expression)
                    .map(|value| value.get().clone())
                    .map_err(|error| error.to_string());
                (native, scalar)
            })
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(capability, Capability::NativeTyped);
        for (native, scalar) in lanes {
            assert_eq!(native, scalar);
        }
    }
}

#[test]
fn should_leave_a_constant_logical_operand_to_scalar_constant_pruning() {
    // Arrange
    use IntegerOperation::Div;
    use IntegerWidth::I32;
    let schema = [("i".into(), DataType::Int)];
    let divides = || {
        binary(
            integer(Div, I32, Expr::IntegerLiteral(1), column("i")),
            BinaryOp::Eq,
            Expr::IntegerLiteral(0),
        )
    };
    let expressions = [
        binary(divides(), BinaryOp::And, Expr::BoolLiteral(false)),
        binary(divides(), BinaryOp::Or, Expr::BoolLiteral(true)),
    ];

    for expression in expressions {
        // Act
        let capability = capability::expression(&expression, &schema, &[]);

        // Assert
        assert_eq!(capability, Capability::BoundedScalarExpression);
    }
}

#[test]
fn should_read_the_same_columns_through_per_batch_bound_references() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let batch = TypedBatch::from_columns(
        &controls,
        &[
            ("a".into(), DataType::BigInt),
            ("b".into(), DataType::BigInt),
        ],
        &[
            vec![Value::Int64(1), Value::Null, Value::Int64(3)],
            vec![Value::Int64(10), Value::Int64(20), Value::Null],
        ],
        3,
        None,
    )
    .expect("integer columns");
    for expression in expressions_over_two_columns() {
        let unbound = (0..batch.len())
            .map(|lane| {
                operations::native_value(&batch, lane, &expression, &[])
                    .map(super::super::Cell::to_owned)
                    .expect("unbound value")
            })
            .collect::<Vec<_>>();

        // Act
        let mut bound = Vec::new();
        let native = batch
            .visit_native(&controls, &expression, &[], |_, cell| {
                bound.push(cell.to_owned());
                Ok(())
            })
            .expect("bound visit");

        // Assert
        assert!(native);
        assert_eq!(bound, unbound);
    }
}

pub(super) fn expressions_over_two_columns() -> Vec<Expr> {
    use IntegerOperation::{Add, Mul};
    use IntegerWidth::I64;
    vec![
        integer(
            Add,
            I64,
            column("a"),
            integer(Mul, I64, column("b"), column("a")),
        ),
        case(
            vec![(
                binary(column("a"), BinaryOp::Gt, Expr::IntegerLiteral(1)),
                column("b"),
            )],
            Some(column("a")),
        ),
    ]
}

/// Refs #1851. A masked minimum must not overflow until the branch is taken.
#[test]
fn should_negate_only_selected_integer_case_lanes_at_the_declared_width() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let expression = case(
        vec![(
            binary(column("kind"), BinaryOp::Eq, text("credit")),
            Expr::IntegerNegate {
                expr: Box::new(column("net")),
                width: IntegerWidth::I32,
            },
        )],
        Some(Expr::IntegerLiteral(0)),
    );
    let batch = TypedBatch::from_columns(
        &controls,
        &[
            ("kind".into(), DataType::Text),
            ("net".into(), DataType::Int),
        ],
        &[
            vec![
                Value::String("debit".into()),
                Value::String("credit".into()),
                Value::String("credit".into()),
                Value::String("credit".into()),
            ],
            vec![
                Value::Int64(i64::from(i32::MIN)),
                Value::Int64(7),
                Value::Null,
                Value::Int64(i64::from(i32::MIN)),
            ],
        ],
        4,
        None,
    )
    .unwrap();
    let functions = HashMap::new();
    let env = super::super::scalar::Environment {
        controls: &controls,
        params: &[],
        functions: &functions,
        session: None,
        search: None,
    };

    // Act
    let mut seen = Vec::new();
    let result = batch.visit_native(&controls, &expression, &[], |_, cell| {
        seen.push(cell.to_owned());
        Ok(())
    });
    let scalar = env.evaluate(&batch, 3, &expression).unwrap_err();

    // Assert
    assert_eq!(
        capability::expression(&expression, batch.schema(), &[]),
        Capability::NativeTyped
    );
    assert_eq!(seen, [Value::Int64(0), Value::Int64(-7), Value::Null]);
    assert_eq!(result.unwrap_err().to_string(), scalar.to_string());
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

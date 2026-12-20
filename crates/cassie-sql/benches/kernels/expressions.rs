//! The public expression parser is the narrowest entry to literal decoders
//! and precedence handling. Parsing is excluded from the AST-only cases.
use super::{black_box, CassieStressRunner, OperationUnit, Sample};
use cassie_sql::{
    ast::{BinaryOp, Expr, RuntimeStatementRef, StatementRouteRef},
    default_expression::parse_volatile_default_expression,
    functions, parameter_count, parse_statement,
    parser::parse_expression,
};

fn should_bind_multiplication_before_addition(expression: &Expr) {
    // Arrange
    let numbers = (1, 2, 3);
    // Act
    let Expr::Binary { left, op, right } = expression else {
        panic!("binary sum")
    };
    let Expr::Binary {
        left: factor,
        op: product,
        right: multiplier,
    } = right.as_ref()
    else {
        panic!("binary product")
    };
    // Assert
    assert_eq!(*op, BinaryOp::Add);
    assert_eq!(*product, BinaryOp::Mul);
    assert!(matches!(left.as_ref(), Expr::IntegerLiteral(n) if *n == numbers.0));
    assert!(matches!(factor.as_ref(), Expr::IntegerLiteral(n) if *n == numbers.1));
    assert!(matches!(multiplier.as_ref(), Expr::IntegerLiteral(n) if *n == numbers.2));
}

fn expressions(runner: &mut CassieStressRunner) {
    if let Some(sample) = Sample::enabled(runner, "sql_literal_integer", OperationUnit::Operation) {
        let input = "9_223_372_036_854_775_807";
        sample.measure(
            runner,
            128,
            || parse_expression(black_box(input)).expect("integer literal"),
            |expression| {
                assert!(matches!(expression, Expr::IntegerLiteral(i64::MAX)));
            },
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_literal_escape", OperationUnit::Operation) {
        let input = r"E'line\n雪''s'";
        sample.measure(
            runner,
            128,
            || parse_expression(black_box(input)).expect("escaped literal"),
            |expression| {
                assert!(matches!(expression, Expr::StringLiteral(text) if text == "line\n雪's"));
            },
        );
    }
    if let Some(sample) =
        Sample::enabled(runner, "sql_operator_precedence", OperationUnit::Operation)
    {
        sample.measure(
            runner,
            64,
            || parse_expression(black_box("1 + 2 * 3")).expect("arithmetic"),
            |expression| should_bind_multiplication_before_addition(&expression),
        );
    }
}

fn ast(runner: &mut CassieStressRunner) {
    if let Some(sample) = Sample::enabled(runner, "sql_ast_parameters", OperationUnit::Operation) {
        let statement = parse_statement("SELECT id + $2 FROM items WHERE id BETWEEN $1 AND $7")
            .expect("parameterized select");
        sample.measure(
            runner,
            4096,
            || parameter_count(black_box(&statement)),
            |count| assert_eq!(count, 7),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_route_select", OperationUnit::Operation) {
        let statement = parse_statement("SELECT id FROM items").expect("select");
        sample.measure(
            runner,
            16_384,
            || black_box(&statement.statement).route(),
            |route| {
                assert!(matches!(
                    route,
                    StatementRouteRef::Runtime(RuntimeStatementRef::Select(_))
                ));
            },
        );
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    expressions(runner);
    ast(runner);
    if let Some(sample) = Sample::enabled(runner, "sql_default_precision", OperationUnit::Operation)
    {
        sample.measure(
            runner,
            2048,
            || parse_volatile_default_expression(black_box(" ((CURRENT_TIMESTAMP (3))) ")),
            |actual| assert_eq!(actual.as_deref(), Some("CURRENT_TIMESTAMP")),
        );
    }
    for (name, input, expected) in [
        ("sql_function_qualified", "Pg_Catalog.Abs", Some("abs")),
        ("sql_function_miss", "pg_catalog.unknown_function", None),
    ] {
        if let Some(sample) = Sample::enabled(runner, name, OperationUnit::Operation) {
            sample.measure(
                runner,
                256,
                || functions::function(black_box(input)),
                |function| {
                    assert_eq!(function.map(|entry| entry.name), expected);
                },
            );
        }
    }
}

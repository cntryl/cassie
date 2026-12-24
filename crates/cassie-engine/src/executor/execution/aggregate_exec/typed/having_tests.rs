//! HAVING keeps exactly the groups whose predicate is SQL true.
use super::having::Having;
use super::*;
use crate::executor::filter::ControlledFilter;
use crate::sql::ast::BinaryOp;
use std::time::Instant;

fn fixture() -> (Cassie, CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE ledger (id INT PRIMARY KEY, g INT, a INT, b INT, n NUMERIC)",
            vec![],
        )
        .expect("table");
    // g=1: SUM(a)=SUM(b)=7; g=2: SUM(a)=3, SUM(b)=1; g=3: SUM(a) is NULL; g=4: SUM(a)=SUM(b)=7.
    cassie
        .execute_sql(
            &session,
            "INSERT INTO ledger VALUES (1, 1, 5, 5, 1.5), (2, 1, 2, 2, 1.5), \
             (3, 2, 3, 1, 2.0), (4, 2, NULL, 0, NULL), (5, 3, NULL, 4, 0.5), (6, 4, 7, 7, NULL)",
            vec![],
        )
        .expect("rows");
    (cassie, session)
}

fn groups(cassie: &Cassie, session: &CassieSession, having: &str) -> Vec<Value> {
    let statement = crate::sql::parse_statement(&format!(
        "SELECT g FROM ledger GROUP BY g HAVING {having} ORDER BY g"
    ))
    .expect("statement");
    let plan =
        super::super::super::build_logical_plan_in_session(cassie, Some(session), &statement)
            .expect("plan");
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    try_execute(
        cassie,
        Some(session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("having query")
    .expect("typed grouped output")
    .iter()
    .map(|row| row.entries()[0].1.clone())
    .collect()
}

#[test]
fn should_keep_only_groups_whose_integer_sums_differ() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "SUM(a) <> SUM(b)");

    // Assert
    assert_eq!(kept, [Value::Int64(2)]);
}

#[test]
fn should_keep_groups_whose_integer_sum_equals_a_literal_on_the_left() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "7 = SUM(a)");

    // Assert
    assert_eq!(kept, [Value::Int64(1), Value::Int64(4)]);
}

#[test]
fn should_drop_a_group_whose_compared_sum_is_null() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "SUM(a) < SUM(b)");

    // Assert
    assert_eq!(kept, Vec::<Value>::new());
}

#[test]
fn should_compare_a_non_null_count_with_an_integer_literal() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "COUNT(a) >= 2");

    // Assert
    assert_eq!(kept, [Value::Int64(1)]);
}

#[test]
fn should_compare_a_group_key_with_an_integer_literal() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "g > 2");

    // Assert
    assert_eq!(kept, [Value::Int64(3), Value::Int64(4)]);
}

#[test]
fn should_compare_a_group_key_with_a_count() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "COUNT(*) = g");

    // Assert
    assert_eq!(kept, [Value::Int64(2)]);
}

#[test]
fn should_compare_numeric_sums_through_the_general_evaluator() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let kept = groups(&cassie, &session, "SUM(n) > 2");

    // Assert
    assert_eq!(kept, [Value::Int64(1)]);
}

#[test]
fn should_decide_directly_only_comparisons_of_named_outputs_or_integer_literals() {
    // Arrange
    let (cassie, _) = fixture();
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    let functions = std::collections::HashMap::new();
    let names = ["g", "s", "t"];
    let binary = |left: &str, op: BinaryOp, right: Expr| Expr::Binary {
        left: Box::new(Expr::Column(left.to_owned())),
        op,
        right: Box::new(right),
    };
    let cases = [
        binary("s", BinaryOp::NotEq, Expr::Column("t".to_owned())),
        binary("s", BinaryOp::Gte, Expr::IntegerLiteral(2)),
        binary("missing", BinaryOp::Eq, Expr::IntegerLiteral(2)),
        binary("s", BinaryOp::Add, Expr::IntegerLiteral(2)),
        binary("s", BinaryOp::Lt, Expr::NumberLiteral(2.5)),
    ];

    // Act
    let fast = cases
        .iter()
        .map(|expr| {
            let filter = ControlledFilter::new(expr, &[], None, &functions, None, &controls);
            Having::new(filter, expr, &names).is_fast()
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(fast, [true, true, false, false, false]);
}

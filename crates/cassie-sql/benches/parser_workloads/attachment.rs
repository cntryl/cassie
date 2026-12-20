use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_sql::ast::{
    Expr, ParsedStatement, QueryStatement, RuntimeStatementRef, SelectItem, StatementRouteRef,
    SubqueryKind,
};
use cassie_sql::attachment::rebind_attachment;
use cassie_sql::{parameter_count, parse_statement};

use super::{case, with_setup_time, STATEMENT_INVOCATIONS};

const SQL: &str = "SELECT (SELECT $2 AS value FROM docs WHERE id = $1) AS nested_score";

#[derive(Debug, PartialEq, Eq)]
struct Outcome(u32);

fn should_preserve_the_nested_query_when_attaching_a_runtime_type() {
    // Arrange
    let parsed = parse_statement(SQL).expect("nested scalar query");
    let expected_syntax = serde_json::to_value(&parsed).expect("encode syntax before rebinding");

    // Act
    let mut attached: ParsedStatement<Outcome> = rebind_attachment(parsed);
    let QueryStatement::Select(select) = &mut attached.statement else {
        panic!("SELECT");
    };
    let SelectItem::Expr {
        expr: Expr::Subquery(subquery),
        alias: Some(alias),
    } = &mut select.projection[0]
    else {
        panic!("aliased scalar subquery");
    };
    let initial_outcome = subquery.outcome.replace(Outcome(27));

    // Assert
    assert_eq!(initial_outcome, None);
    assert_eq!(subquery.outcome, Some(Outcome(27)));
    assert_eq!(alias, "nested_score");
    assert!(matches!(subquery.kind, SubqueryKind::Scalar));
    assert!(matches!(
        attached.statement.route(),
        StatementRouteRef::Runtime(RuntimeStatementRef::Select(_))
    ));
    assert_eq!(parameter_count(&attached), 2);
    assert_eq!(
        serde_json::to_value(attached).expect("encode syntax after rebinding"),
        expected_syntax
    );
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    let case = case("ast_rebind", "nested", 1, OperationUnit::Statement)
        .parameter("statement_bytes", SQL.len().to_string());
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        should_preserve_the_nested_query_when_attaching_a_runtime_type();
        let case = with_setup_time(case, setup_started.elapsed());
        runner.measure_counted_batch(case, STATEMENT_INVOCATIONS, || {
            let parsed = parse_statement(black_box(SQL)).expect("nested scalar query");
            black_box(rebind_attachment::<Outcome, _>(parsed));
            1
        });
    }
}

use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_sql::ast::{BinaryOp, Expr, QueryStatement};
use cassie_sql::definition_guard::{legacy_query_sql, query_sql, DefinitionError};
use cassie_sql::parse_statement;

use super::{case, with_setup_time, STATEMENT_INVOCATIONS};

const SQL: &str = "WITH active AS (SELECT id, tenant FROM docs WHERE enabled) \
    SELECT active.id, tags.label FROM active JOIN tags ON tags.doc_id = active.id \
    WHERE active.tenant IS NOT DISTINCT FROM 7 ORDER BY active.id";
const LEGACY_MESSAGE: &str = "IS [NOT] DISTINCT FROM is not supported in persisted definitions; legacy definition semantics do not admit this operator";

fn should_recognize_the_null_safe_filter_in_valid_definition_sql() {
    // Arrange
    let parsed = parse_statement(SQL).expect("valid durable query");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    assert_eq!(select.ctes.len(), 1);
    assert!(matches!(
        select.filter,
        Some(Expr::Binary {
            op: BinaryOp::IsNotDistinctFrom,
            ..
        })
    ));

    // Act
    let current = query_sql(SQL);
    let legacy = legacy_query_sql(SQL);

    // Assert
    assert!(current.is_ok());
    assert!(
        matches!(legacy, Err(DefinitionError::Unsupported(message)) if message == LEGACY_MESSAGE)
    );
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    let current = case("durable_query", "current", 1, OperationUnit::Statement)
        .parameter("statement_bytes", SQL.len().to_string());
    let legacy = case(
        "durable_query",
        "legacy_refusal",
        1,
        OperationUnit::Statement,
    )
    .parameter("statement_bytes", SQL.len().to_string());
    let run_current = runner.is_enabled(&current);
    let run_legacy = runner.is_enabled(&legacy);
    if !run_current && !run_legacy {
        return;
    }
    let setup_started = Instant::now();
    should_recognize_the_null_safe_filter_in_valid_definition_sql();
    let setup_elapsed = setup_started.elapsed();
    if run_current {
        let current = with_setup_time(current, setup_elapsed);
        runner.measure_counted_batch(current, STATEMENT_INVOCATIONS, || {
            query_sql(black_box(SQL)).expect("current definition admits a null-safe filter");
            1
        });
    }
    if run_legacy {
        let legacy = with_setup_time(legacy, setup_elapsed);
        runner.measure_counted_batch(legacy, STATEMENT_INVOCATIONS, || {
            black_box(
                legacy_query_sql(black_box(SQL))
                    .expect_err("legacy definition refuses a null-safe filter"),
            );
            1
        });
    }
}

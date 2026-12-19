use super::{used, SelectParts};
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};
use cassie_sql::ast::QueryStatement;
use std::time::Instant;

fn unlimited() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&ExecutionSettings::default(), Instant::now())
}

#[test]
fn should_keep_only_reachable_ctes() {
    // Arrange
    let sql = "WITH a AS (SELECT 1 AS n), b AS (SELECT n FROM a), c AS (SELECT 2) SELECT n FROM b";
    let parsed = cassie_sql::parse_statement(sql).expect("parse");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT")
    };

    // Act
    let live = used(&SelectParts::of(&select), &unlimited()).expect("analyze");

    // Assert
    assert!(live.contains(0));
    assert!(live.contains(1));
    assert!(!live.contains(2));
}

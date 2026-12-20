use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_sql::parser::{parse_statement, SqlErrorKind};

use super::{case, with_setup_time, STATEMENT_INVOCATIONS};

struct Diagnostic {
    scale: &'static str,
    sql: &'static str,
    kind: SqlErrorKind,
    message: &'static str,
}

fn should_report_the_exact_diagnostic(fixture: &Diagnostic) {
    // Arrange
    let sql = fixture.sql;

    // Act
    let error = parse_statement(sql).expect_err("the diagnostic fixture is rejected");

    // Assert
    assert_eq!(error.kind(), fixture.kind);
    assert_eq!(error.message(), fixture.message);
}

const DIAGNOSTICS: [Diagnostic; 3] = [
    Diagnostic {
        scale: "incomplete_select",
        sql: "SELECT DISTINCT",
        kind: SqlErrorKind::Syntax,
        message: "missing projection in SELECT statement",
    },
    Diagnostic {
        scale: "unterminated_literal",
        sql: "CREATE FUNCTION unfinished() RETURNS INT AS $label$ SELECT 1",
        kind: SqlErrorKind::Syntax,
        message: "unterminated dollar-quoted function body",
    },
    Diagnostic {
        scale: "duplicate_column",
        sql: "CREATE TABLE docs (id INT, id TEXT)",
        kind: SqlErrorKind::DuplicateColumn,
        message: "column \"id\" specified more than once",
    },
];

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for fixture in &DIAGNOSTICS {
        let case = case("diagnostic", fixture.scale, 1, OperationUnit::Statement)
            .parameter("statement_bytes", fixture.sql.len().to_string());
        if runner.is_enabled(&case) {
            let setup_started = Instant::now();
            should_report_the_exact_diagnostic(fixture);
            let case = with_setup_time(case, setup_started.elapsed());
            runner.measure_counted_batch(case, STATEMENT_INVOCATIONS, || {
                black_box(parse_statement(black_box(fixture.sql)).expect_err("expected refusal"));
                1
            });
        }
    }
}

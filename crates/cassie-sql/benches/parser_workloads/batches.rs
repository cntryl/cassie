use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_sql::ast::{ParsedStatement, StatementFamily, StatementRouteRef};
use cassie_sql::{parameter_count, parse_statement};

use super::{case, grammar, with_setup_time, SCALES};

struct Statement {
    sql: &'static str,
    family: StatementFamily,
    parameters: usize,
}

fn should_route_the_expected_family_and_count_parameter_slots(
    expected: &Statement,
    parsed: &ParsedStatement,
) {
    // Arrange
    let expected_family = expected.family;
    let slots = expected.parameters;

    // Act
    let route = parsed.statement.route();
    let parameters = parameter_count(parsed);

    // Assert
    let family = match route {
        StatementRouteRef::Runtime(_) => StatementFamily::Runtime,
        StatementRouteRef::Catalog(_) => StatementFamily::Catalog,
        StatementRouteRef::Projection(_) => StatementFamily::Projection,
        StatementRouteRef::Retention(_) => StatementFamily::Retention,
    };
    assert_eq!(parsed.raw_sql, expected.sql);
    assert_eq!(family, expected_family);
    assert_eq!(parameters, slots, "{}", expected.sql);
}

const STATEMENTS: [Statement; 8] = [
    Statement {
        sql: grammar::NESTED_CTE,
        family: StatementFamily::Runtime,
        parameters: 3,
    },
    Statement {
        sql: grammar::INSERT,
        family: StatementFamily::Runtime,
        parameters: 4,
    },
    Statement {
        sql: grammar::UPDATE,
        family: StatementFamily::Runtime,
        parameters: 1,
    },
    Statement {
        sql: grammar::TABLE,
        family: StatementFamily::Catalog,
        parameters: 0,
    },
    Statement {
        sql: grammar::ROLLUP,
        family: StatementFamily::Projection,
        parameters: 0,
    },
    Statement {
        sql: "CREATE RETENTION POLICY recent ON events USING event_at RETAIN FOR '1 day'",
        family: StatementFamily::Retention,
        parameters: 0,
    },
    Statement {
        sql: "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
        family: StatementFamily::Runtime,
        parameters: 0,
    },
    Statement {
        sql: "SELECT id, CASE WHEN score < $1 THEN 'low' ELSE 'ok' END AS bucket \
              FROM docs WHERE title LIKE $2 ORDER BY id",
        family: StatementFamily::Runtime,
        parameters: 2,
    },
];

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for size in SCALES {
        let mixed = case(
            "mixed_batch",
            &format!("{size}-statements"),
            size,
            OperationUnit::Statement,
        );
        let walk = case(
            "ast_walk",
            &format!("{size}-cached"),
            size,
            OperationUnit::Statement,
        );
        let run_mixed = runner.is_enabled(&mixed);
        let run_walk = runner.is_enabled(&walk);
        if !run_mixed && !run_walk {
            continue;
        }

        let setup_started = Instant::now();
        let statements: Vec<_> = STATEMENTS.iter().cycle().take(size).collect();
        let parsed: Vec<_> = statements
            .iter()
            .map(|spec| parse_statement(spec.sql).expect("valid mixed grammar"))
            .collect();
        for (expected, item) in statements.iter().zip(&parsed) {
            should_route_the_expected_family_and_count_parameter_slots(expected, item);
        }

        let units = u64::try_from(size).expect("fixture count fits u64");
        let setup_elapsed = setup_started.elapsed();
        if run_mixed {
            runner.measure_counted_batch(with_setup_time(mixed, setup_elapsed), 16, || {
                let statements: Vec<_> = statements
                    .iter()
                    .map(|spec| parse_statement(black_box(spec.sql)).expect("valid mixed grammar"))
                    .collect();
                black_box(statements);
                units
            });
        }
        if run_walk {
            runner.measure_counted_batch(with_setup_time(walk, setup_elapsed), 64, || {
                for statement in &parsed {
                    let statement = black_box(statement);
                    black_box((statement.statement.route(), parameter_count(statement)));
                }
                units
            });
        }
    }
}

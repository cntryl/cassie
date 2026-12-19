use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_sql::ast::{BinaryOp, Expr, QueryStatement, SelectItem};
use cassie_sql::{parameter_count, parse_statement};

#[path = "parser_workloads/mod.rs"]
mod parser_workloads;

const PARSER_INVOCATIONS_PER_SAMPLE: usize = 8;
const PLANNING_SQL: &str =
    "SELECT id, title FROM bench_documents WHERE score >= $1 ORDER BY id LIMIT 20";

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_parser",
    );
    let case = stress::StressCase::new("sql_parser", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            128,
            "tier2_subsystem_parser/128",
        ),
        stress::OperationUnit::Statement,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        should_parse_the_complete_planning_shape();
        let fixture = ParserFixture::new(128);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            PARSER_INVOCATIONS_PER_SAMPLE,
            || fixture.parse(),
        );
    }

    for operator_count in [8, 16, 32, 64, 128] {
        let fixture_scale = format!("{operator_count}-operators");
        let case = stress::StressCase::new("sql_parser_qualified_operators", fixture_scale)
            .parameter("operators_per_expression", operator_count.to_string())
            .runtime_contract(
                stress::FixtureDeclaration::new(
                    performance_benchmarks::FixtureClass::Subsystem,
                    1,
                    format!("tier2_subsystem_parser/qualified_operators/{operator_count}"),
                ),
                stress::OperationUnit::Statement,
            );
        if runner.is_enabled(&case) {
            let setup_started = Instant::now();
            let fixture = QualifiedOperatorParserFixture::new(operator_count);
            should_parse_the_exact_qualified_operator_chain(&fixture.statement, operator_count);
            runner.measure_counted_batch(
                case.parameter("statement_bytes", fixture.statement.len().to_string())
                    .metadata(
                        "setup_time_ns",
                        setup_started.elapsed().as_nanos().max(1).to_string(),
                    ),
                64,
                || fixture.parse(),
            );
        }
    }
    for (name, sql) in cassie_bench_support::application_statements::STATEMENTS {
        let case = stress::StressCase::new("sql_parser_application", name)
            .parameter("statement_bytes", sql.len().to_string())
            .runtime_contract(
                stress::FixtureDeclaration::new(
                    performance_benchmarks::FixtureClass::Subsystem,
                    1,
                    format!("tier2_subsystem_parser/application/{name}"),
                ),
                stress::OperationUnit::Statement,
            );
        if runner.is_enabled(&case) {
            let setup_started = Instant::now();
            should_preserve_the_application_projection(name, sql);
            let case = parser_workloads::with_setup_time(case, setup_started.elapsed());
            runner.measure_counted_batch(case, PARSER_INVOCATIONS_PER_SAMPLE, || {
                std::hint::black_box(
                    parse_statement(std::hint::black_box(sql))
                        .expect("application statement should parse"),
                );
                1
            });
        }
    }
    parser_workloads::measure(&mut runner);
    runner.finish();
}

struct ParserFixture {
    statements: Vec<&'static str>,
}

impl ParserFixture {
    fn new(count: usize) -> Self {
        Self {
            statements: vec![PLANNING_SQL; count],
        }
    }

    fn parse(&self) -> u64 {
        let parsed = self
            .statements
            .iter()
            .map(|sql| parse_statement(sql).expect("benchmark SQL should parse"))
            .collect::<Vec<_>>();
        std::hint::black_box(parsed);
        u64::try_from(self.statements.len()).expect("statement count fits u64")
    }
}

struct QualifiedOperatorParserFixture {
    statement: String,
}

impl QualifiedOperatorParserFixture {
    fn new(operator_count: usize) -> Self {
        assert!((1..=2_048).contains(&operator_count));
        let mut statement = String::from("SELECT 1");
        for _ in 0..operator_count {
            statement.push_str(" OPERATOR(pg_catalog.+) 1");
        }
        Self { statement }
    }

    fn parse(&self) -> u64 {
        let parsed = parse_statement(&self.statement)
            .expect("qualified-operator benchmark SQL should parse");
        std::hint::black_box(parsed);
        1
    }
}

fn should_parse_the_complete_planning_shape() {
    // Arrange
    let sql = PLANNING_SQL;
    // Act
    let parsed = parse_statement(sql).expect("planning SQL");
    // Assert
    let cassie_sql::ast::QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT");
    };
    assert_eq!(select.projection.len(), 2);
    assert!(select.filter.is_some());
    assert_eq!(select.order.len(), 1);
    assert!(select.limit.is_some());
}

fn should_parse_the_exact_qualified_operator_chain(sql: &str, count: usize) {
    // Arrange
    let parsed = parse_statement(sql).expect("qualified operator fixture");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    let [SelectItem::Expr { expr, .. }] = select.projection.as_slice() else {
        panic!("single chain projection");
    };

    // Act
    let mut current = expr;
    for _ in 0..count {
        let Expr::Binary {
            left,
            op: BinaryOp::Add,
            right,
        } = current
        else {
            panic!("expected one addition per operator");
        };
        assert!(matches!(right.as_ref(), Expr::IntegerLiteral(1)));
        current = left;
    }

    // Assert
    assert!(matches!(current, Expr::IntegerLiteral(1)));
}

fn should_preserve_the_application_projection(name: &str, sql: &str) {
    // Arrange
    let width = match name {
        "unbalanced_journals" => 1,
        "quarter_fact_scan"
        | "effective_permissions"
        | "permission_granted"
        | "permission_ungranted"
        | "user_without_membership"
        | "users_with_permission" => 2,
        "monthly_sales_trend"
        | "regional_category_sales"
        | "profit_and_loss"
        | "large_posting_totals" => 3,
        "regional_quarter_rollup" => 4,
        "cash_flow" => 5,
        "balance_sheet" => 6,
        _ => panic!("application workload is missing an expected projection: {name}"),
    };

    // Act
    let parsed = parse_statement(sql).expect("application statement should parse");
    let slots = parameter_count(&parsed);
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("application statement should be SELECT");
    };

    // Assert
    assert_eq!(select.projection.len(), width);
    assert_eq!(slots, 0);
}

use std::hint::black_box;
use std::time::{Duration, Instant};

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_sql::parse_statement;

mod attachment;
mod batches;
mod diagnostic;
mod durable;
mod grammar;
mod identifier_keys;

const SCALES: [usize; 3] = [8, 32, 128];
const STATEMENT_INVOCATIONS: usize = 64;

pub(super) fn measure(runner: &mut CassieStressRunner) {
    measure_projection(runner);
    grammar::measure(runner);
    diagnostic::measure(runner);
    durable::measure(runner);
    batches::measure(runner);
    attachment::measure(runner);
    identifier_keys::measure(runner);
}

fn measure_projection(runner: &mut CassieStressRunner) {
    for width in SCALES {
        let case = case(
            "projection",
            &format!("{width}-columns"),
            1,
            OperationUnit::Statement,
        )
        .parameter("projection_width", width.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }

        let setup_started = Instant::now();
        let items = (1..=width)
            .map(|index| format!("${index} AS column_{index}"))
            .collect::<Vec<_>>();
        let sql = format!("SELECT {}", items.join(", "));
        let parsed = parse_statement(&sql).expect("valid parameter projection");
        grammar::should_preserve_projection_parameters(&parsed, width);
        runner.measure_counted_batch(
            with_setup_time(
                case.parameter("statement_bytes", sql.len().to_string()),
                setup_started.elapsed(),
            ),
            STATEMENT_INVOCATIONS,
            || parse_one(&sql),
        );
    }
}

fn parse_one(sql: &str) -> u64 {
    black_box(parse_statement(black_box(sql)).expect("valid parser fixture"));
    1
}

pub(super) fn with_setup_time(case: StressCase, setup_elapsed: Duration) -> StressCase {
    case.metadata("setup_time_ns", setup_elapsed.as_nanos().max(1).to_string())
}

fn case(group: &str, scale: &str, fixture_rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(format!("sql_parser_{group}"), scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            fixture_rows,
            format!("tier2_subsystem_parser/{group}/{scale}"),
        ),
        unit,
    )
}

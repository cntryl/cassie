use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_expressions::eval::number_format::to_number;

mod expression_batches;

const TEMPLATE: &str = "9G999D99S";

const VALUES: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_expressions",
    );
    let case = stress::StressCase::new("numeric_template_eval", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            VALUES,
            "tier2_subsystem_expressions/128",
        ),
        stress::OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let values = (0..VALUES)
            .map(|index| {
                let sign = if index % 2 == 0 { '+' } else { '-' };
                format!("1,{index:03}.25{sign}")
            })
            .collect::<Vec<_>>();
        should_preserve_sign_and_scale_through_numeric_templates(&values);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            64,
            || {
                for value in &values {
                    std::hint::black_box(
                        to_number(value, TEMPLATE).expect("valid numeric literal"),
                    );
                }
                u64::try_from(values.len()).expect("value count fits")
            },
        );
    }
    expression_batches::run(&mut runner);
    runner.finish();
}

fn should_preserve_sign_and_scale_through_numeric_templates(inputs: &[String]) {
    // Arrange
    for (index, input) in inputs.iter().enumerate() {
        let sign = if index % 2 == 0 { "" } else { "-" };
        let expected = format!("{sign}{}.25", 1000 + index);
        // Act
        let number = to_number(input, TEMPLATE).expect("valid numeric literal");
        // Assert
        assert_eq!(number.to_string(), expected);
    }
}

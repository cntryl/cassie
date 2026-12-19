use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_sql::column_identifier::ColumnIdentifierPath;

mod kernels;

const QUOTED_SQL: &str = "$body$SELECT $$quoted$$, $1$body$";
const LITERALS_PER_SAMPLE: u64 = 32_768;
const IDENTIFIERS_PER_SAMPLE: u64 = 4_096;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_sql",
    );
    let case = stress::StressCase::new("prebuilt_identifier_key", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_sql/micro",
        ),
        stress::OperationUnit::Key,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        should_extract_the_exact_reference_key();
        let inputs = (0..IDENTIFIERS_PER_SAMPLE)
            .map(|index| format!(r#"public."BenchmarkField{index}""#))
            .collect::<Vec<_>>();
        let case = case.metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().max(1).to_string(),
        );
        runner.measure_micro_batch(case, IDENTIFIERS_PER_SAMPLE, || {
            for raw in &inputs {
                std::hint::black_box(ColumnIdentifierPath::reference_field_key(raw));
            }
            IDENTIFIERS_PER_SAMPLE
        });
    }
    let lexical = stress::StressCase::new("dollar_quoted_content", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_sql/micro",
        ),
        stress::OperationUnit::Text,
    );
    if runner.is_enabled(&lexical) {
        let setup_started = Instant::now();
        should_find_only_matching_dollar_delimiters();
        let lexical = lexical.metadata(
            "setup_time_ns",
            setup_started.elapsed().as_nanos().max(1).to_string(),
        );
        runner.measure_micro_batch(lexical, LITERALS_PER_SAMPLE, || {
            for _ in 0..LITERALS_PER_SAMPLE {
                std::hint::black_box(cassie_sql::parser::dollar_quoted_content(
                    std::hint::black_box(QUOTED_SQL),
                ));
            }
            LITERALS_PER_SAMPLE
        });
    }
    kernels::run(&mut runner);
    runner.finish();
}

fn should_extract_the_exact_reference_key() {
    // Arrange
    let references = [
        r#"public."BenchmarkField""#,
        "public.BenchmarkField",
        r#"app."a.b""#,
    ];
    // Act
    let keys = references.map(ColumnIdentifierPath::reference_field_key);
    // Assert
    assert_eq!(keys, [r#""BenchmarkField""#, "benchmarkfield", r#""a.b""#]);
}

fn should_find_only_matching_dollar_delimiters() {
    // Arrange
    let malformed = "$body$untagged$$";
    // Act
    let content = cassie_sql::parser::dollar_quoted_content(QUOTED_SQL);
    // Assert
    assert_eq!(content, Some("SELECT $$quoted$$, $1"));
    assert_eq!(cassie_sql::parser::dollar_quoted_content(malformed), None);
}

use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_search::analyzer::AnalyzerConfig;
use cassie_search::query::CompiledQuery;
use cassie_search::tokenize;

use super::search_lexical_oracles as oracle;

const OWNER: &str = "tier1_hotpath_search_vector";
const BATCH_SIZE: usize = 128;

pub(super) fn run(runner: &mut CassieStressRunner) {
    tokenize_texts(runner);
    analyze_texts(runner);
    prepare_queries(runner);
}

fn tokenize_texts(runner: &mut CassieStressRunner) {
    for (scale, fixtures) in [
        ("ascii-short", oracle::SHORT_ASCII),
        ("ascii-long", oracle::LONG_ASCII),
        ("unicode", oracle::UNICODE),
        ("stop-only", oracle::STOP_ONLY),
        ("empty", oracle::EMPTY),
        ("punctuation", oracle::PUNCTUATION),
    ] {
        let case = kernel("search_tokenize", scale, OperationUnit::Text);
        if runner.is_enabled(&case) {
            let setup = Instant::now();
            oracle::should_tokenize_to_expected_terms(fixtures);
            let inputs = fixtures.iter().map(|&(input, _)| input).collect::<Vec<_>>();
            measure(runner, case, &inputs, setup, |input| {
                black_box(tokenize(input)).len()
            });
        }
    }
}

fn analyze_texts(runner: &mut CassieStressRunner) {
    let case = kernel("search_analyze", "positioned", OperationUnit::Text);
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = AnalyzerConfig::default();
        oracle::should_preserve_positions_across_stop_word_removal(&analyzer);
        measure(runner, case, &[oracle::STOP_GAPS], setup, |input| {
            black_box(analyzer.analyze_positioned(input)).len()
        });
    }

    let case = kernel("search_analyze", "ascii-occurrences", OperationUnit::Text);
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = AnalyzerConfig::default();
        oracle::should_preserve_ascii_origin_spans(&analyzer);
        measure(runner, case, &[oracle::STOP_GAPS], setup, |input| {
            black_box(analyzer.token_occurrences(input)).len()
        });
    }

    let case = kernel("search_analyze", "unicode-occurrences", OperationUnit::Text);
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = oracle::configured(&[("accent_folding", "true")]);
        oracle::should_preserve_unicode_origin_spans(&analyzer);
        measure(runner, case, &[oracle::UNICODE_SPANS], setup, |input| {
            black_box(analyzer.token_occurrences(input)).len()
        });
    }

    let case = kernel("search_analyze", "unicode-spans", OperationUnit::Text);
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = oracle::configured(&[("accent_folding", "true")]);
        let terms = ["cafe".to_owned(), "ete".to_owned()];
        oracle::should_highlight_only_the_selected_unicode_term(&analyzer, &terms);
        measure(runner, case, &[oracle::UNICODE_SPANS], setup, |input| {
            black_box(analyzer.matching_spans(input, black_box(&terms))).len()
        });
    }

    for &(scale, options, fixture) in oracle::CONFIGURED_CASES {
        let case = kernel("search_analyze", scale, OperationUnit::Text);
        if runner.is_enabled(&case) {
            let setup = Instant::now();
            let analyzer = oracle::configured(options);
            oracle::should_analyze_to_configured_terms(&analyzer, fixture);
            measure(runner, case, &[fixture.0], setup, |input| {
                black_box(analyzer.analyze(input)).len()
            });
        }
    }
}

fn prepare_queries(runner: &mut CassieStressRunner) {
    let case = kernel(
        "search_query_prepare",
        "terms-analysis",
        OperationUnit::Query,
    );
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = AnalyzerConfig::default();
        for &fixture in oracle::QUERY_TERMS {
            oracle::should_analyze_to_configured_terms(&analyzer, fixture);
        }
        let inputs = oracle::QUERY_TERMS
            .iter()
            .map(|&(input, _)| input)
            .collect::<Vec<_>>();
        measure(runner, case, &inputs, setup, |input| {
            black_box(analyzer.analyze(input)).len()
        });
    }

    for (scale, fixtures) in [
        ("boolean-phrase", oracle::BOOLEAN_PHRASE),
        ("escaped-prefix", oracle::ESCAPED_PREFIX),
    ] {
        let case = kernel("search_query_prepare", scale, OperationUnit::Query);
        if runner.is_enabled(&case) {
            let setup = Instant::now();
            let analyzer = AnalyzerConfig::default();
            let inputs = fixtures
                .iter()
                .map(|&(text, expected)| {
                    let input = oracle::query_input(text);
                    oracle::should_compile_to_expected_positive_terms(&analyzer, &input, expected);
                    input
                })
                .collect::<Vec<_>>();
            let inputs = inputs.iter().collect::<Vec<_>>();
            measure(runner, case, &inputs, setup, |input| {
                usize::from(black_box(CompiledQuery::compile(input, &analyzer)).is_ok())
            });
        }
    }

    let case = kernel("search_query_prepare", "rejected", OperationUnit::Query);
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = AnalyzerConfig::default();
        let inputs = oracle::REJECTED
            .iter()
            .map(|&text| {
                let input = oracle::query_input(text);
                oracle::should_reject_invalid_query(&analyzer, &input);
                input
            })
            .collect::<Vec<_>>();
        let inputs = inputs.iter().collect::<Vec<_>>();
        measure(runner, case, &inputs, setup, |input| {
            usize::from(black_box(CompiledQuery::compile(input, &analyzer)).is_ok())
        });
    }
}

fn kernel(workload: &str, scale: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            format!("{OWNER}/{workload}/{scale}"),
        ),
        unit,
    )
}

fn measure<T: Copy>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    inputs: &[T],
    setup: Instant,
    mut output_count: impl FnMut(T) -> usize,
) {
    runner.measure_micro_batch(
        case.metadata(
            "setup_time_ns",
            setup.elapsed().as_nanos().max(1).to_string(),
        ),
        u64::try_from(BATCH_SIZE).expect("batch size fits u64"),
        || {
            let outputs = inputs
                .iter()
                .copied()
                .cycle()
                .take(BATCH_SIZE)
                .map(|input| output_count(black_box(input)))
                .sum::<usize>();
            u64::try_from(outputs).expect("result cardinality fits u64")
        },
    );
}

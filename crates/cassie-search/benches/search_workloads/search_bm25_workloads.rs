use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_search::analyzer::AnalyzerConfig;
use cassie_search::{bm25_score, snippet};

use super::search_bm25_oracles as oracle;

const OWNER: &str = "tier1_hotpath_bm25";
const SCORE_BATCH_SIZE: usize = 252;
const SNIPPET_BATCH_SIZE: usize = 64;

pub(super) fn run(runner: &mut CassieStressRunner) {
    for (scale, fixtures) in [
        ("length-frequency", oracle::LENGTH_FREQUENCY),
        ("boundaries", oracle::BOUNDARIES),
    ] {
        let case = kernel("search_bm25", scale, OperationUnit::Score);
        if runner.is_enabled(&case) {
            let setup = Instant::now();
            oracle::should_score_against_bm25_reference(fixtures);
            let count = u64::try_from(SCORE_BATCH_SIZE).expect("batch size fits u64");
            runner.measure_micro_batch(
                case.metadata(
                    "setup_time_ns",
                    setup.elapsed().as_nanos().max(1).to_string(),
                )
                .metadata("validated_micro", "true")
                .metadata("micro_validation", "varied_inputs_accumulated_output")
                .parameter("terms_per_score", "1"),
                count,
                || {
                    let total = fixtures
                        .iter()
                        .cycle()
                        .take(SCORE_BATCH_SIZE)
                        .map(|&(input, _)| {
                            let [tf, df, n, k1, b, dl, avgdl] = black_box(input);
                            black_box(bm25_score(tf, df, n, k1, b, dl, avgdl))
                        })
                        .sum::<f64>();
                    black_box(total);
                    count
                },
            );
        }
    }

    let case = kernel("search_snippet", "unicode", OperationUnit::Text);
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let analyzer = AnalyzerConfig {
            accent_folding: true,
            ..AnalyzerConfig::default()
        };
        let terms = ["cafe".to_owned(), "東京".to_owned()];
        oracle::should_render_original_unicode_text(&analyzer, &terms);
        runner.measure_micro_batch(
            case.metadata(
                "setup_time_ns",
                setup.elapsed().as_nanos().max(1).to_string(),
            ),
            u64::try_from(SNIPPET_BATCH_SIZE).expect("batch size fits u64"),
            || {
                let rendered = oracle::SNIPPETS
                    .iter()
                    .cycle()
                    .take(SNIPPET_BATCH_SIZE)
                    .filter(|&&(input, _)| {
                        !black_box(snippet(black_box(input), black_box(&terms), &analyzer))
                            .is_empty()
                    })
                    .count();
                u64::try_from(rendered).expect("snippet count fits u64")
            },
        );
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

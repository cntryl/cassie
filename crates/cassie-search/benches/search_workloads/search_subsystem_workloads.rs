use std::collections::{BTreeSet, HashMap};
use std::hint::black_box;
use std::time::{Duration, Instant};

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_search::analyzer::AnalyzerConfig;
use cassie_search::query::CompiledQuery;

use super::{search_subsystem_oracles as oracle, CountedBatch};

const OWNER: &str = "tier2_subsystem_search";
const BATCH_SIZE: usize = 64;
const BUILD_INVOCATIONS: usize = 4;
const VOCABULARY_SIZE: usize = 128;
const UPDATED_INDEX_ROWS: usize = 128;

pub(super) fn run(runner: &mut CassieStressRunner) {
    resolve_vocabulary(runner);
    evaluate_query_batch(runner);
    analyze_text_batch(runner);
    build_indexes(runner);
    replace_document(runner);
    merge_overlapping_candidates(runner);
}

fn resolve_vocabulary(runner: &mut CassieStressRunner) {
    for (scale, input, expected) in [
        (
            "prefix-overlap",
            "sneak* OR sneaker*",
            &["sneak", "sneaker", "sneakerhead", "sneakers"] as &[_],
        ),
        ("unicode-typo", "café~", &["cafe", "cafè", "café", "cafés"]),
        ("sparse-miss", "unlisted*", &[]),
    ] {
        let case = subsystem(
            "search_vocabulary",
            scale,
            VOCABULARY_SIZE,
            OperationUnit::Query,
        );
        if runner.is_enabled(&case) {
            let setup = Instant::now();
            let vocabulary = oracle::words_with_controls();
            assert_eq!(vocabulary.0.len(), VOCABULARY_SIZE);
            let query =
                CompiledQuery::compile(&oracle::query_input(input), &AnalyzerConfig::default())
                    .expect("valid query");
            oracle::should_resolve_only_expected_vocabulary_terms(&query, &vocabulary, expected);
            measure(runner, case, setup.elapsed(), BATCH_SIZE, 1, || {
                black_box(
                    query
                        .resolve(black_box(&vocabulary))
                        .expect("within expansion budget"),
                )
                .positive_terms()
                .len()
            });
        }
    }

    let case = subsystem(
        "search_vocabulary",
        "budget-refusal",
        VOCABULARY_SIZE + 1,
        OperationUnit::Query,
    );
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let vocabulary = oracle::Words(
            (0..=VOCABULARY_SIZE)
                .map(|word| format!("prefix{word:03}"))
                .collect(),
        );
        let query =
            CompiledQuery::compile(&oracle::query_input("pre*"), &AnalyzerConfig::default())
                .expect("valid query");
        oracle::should_refuse_vocabulary_over_the_per_item_budget(&query, &vocabulary);
        measure(runner, case, setup.elapsed(), BATCH_SIZE, 1, || {
            black_box(query.resolve(black_box(&vocabulary)))
                .map_or(0, |resolved| resolved.positive_terms().len())
        });
    }
}

fn evaluate_query_batch(runner: &mut CassieStressRunner) {
    let rows = oracle::CORPUS_TEXTS.len();
    let match_case = subsystem("search_query_batch", "match", rows, OperationUnit::Document);
    let highlight_case = subsystem(
        "search_query_batch",
        "highlight",
        rows,
        OperationUnit::Document,
    );
    let rank_case = subsystem(
        "search_query_batch",
        "compile-resolve-rank",
        rows,
        OperationUnit::Document,
    );
    if [&match_case, &highlight_case, &rank_case]
        .iter()
        .all(|case| !runner.is_enabled(case))
    {
        return;
    }

    let setup = Instant::now();
    let analyzer = AnalyzerConfig::default();
    let documents = oracle::CORPUS_TEXTS.map(|text| oracle::Document::from_text(text, &analyzer));
    let vocabulary = oracle::CORPUS_TEXTS
        .iter()
        .flat_map(|text| analyzer.analyze(text))
        .collect::<BTreeSet<_>>();
    let vocabulary = oracle::Words(vocabulary.into_iter().collect());
    let input = oracle::query_input(oracle::QUERY);
    let resolved = CompiledQuery::compile(&input, &analyzer)
        .expect("valid query")
        .resolve(&vocabulary)
        .expect("within expansion budget");
    let fixture_setup = setup.elapsed();

    if runner.is_enabled(&match_case) {
        let setup = Instant::now();
        oracle::should_match_phrase_slop_and_boolean_intent(&resolved, &documents);
        measure(
            runner,
            match_case,
            fixture_setup + setup.elapsed(),
            BATCH_SIZE,
            rows,
            || {
                documents
                    .iter()
                    .filter(|document| {
                        black_box(resolved.matched_terms(black_box(*document))).is_some()
                    })
                    .count()
            },
        );
    }

    if runner.is_enabled(&highlight_case) {
        let setup = Instant::now();
        oracle::should_highlight_positions_from_satisfied_positive_branches(&resolved, &documents);
        measure(
            runner,
            highlight_case,
            fixture_setup + setup.elapsed(),
            BATCH_SIZE,
            rows,
            || {
                documents
                    .iter()
                    .map(|document| {
                        black_box(resolved.highlight_positions(black_box(document))).len()
                    })
                    .sum()
            },
        );
    }

    if runner.is_enabled(&rank_case) {
        let setup = Instant::now();
        oracle::should_rank_phrase_and_prefix_hits(&resolved, &documents);
        measure(
            runner,
            rank_case,
            fixture_setup + setup.elapsed(),
            BATCH_SIZE,
            rows,
            || {
                let query = CompiledQuery::compile(black_box(&input), &analyzer)
                    .expect("valid query")
                    .resolve(black_box(&vocabulary))
                    .expect("within expansion budget");
                black_box(oracle::rank(&query, black_box(&documents))).len()
            },
        );
    }
}

fn analyze_text_batch(runner: &mut CassieStressRunner) {
    let rows = oracle::REALISTIC_TEXTS.len();
    let case = subsystem(
        "search_analyzer_batch",
        "realistic",
        rows,
        OperationUnit::Document,
    );
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let ids = (0..rows)
            .map(|row| format!("source-{row}"))
            .collect::<Vec<_>>();
        oracle::should_index_exact_terms_from_independent_texts(&ids);
        measure(runner, case, setup.elapsed(), BATCH_SIZE, rows, || {
            let (index, tokens) = oracle::build_text_index(black_box(&ids));
            black_box(index);
            tokens
        });
    }
}

fn build_indexes(runner: &mut CassieStressRunner) {
    for (scale, rows) in [("construct-64", 64), ("construct-512", 512)] {
        let case = subsystem("search_index", scale, rows, OperationUnit::Document);
        if runner.is_enabled(&case) {
            let setup = Instant::now();
            let fixture = oracle::IndexRows::new(rows);
            oracle::should_build_exact_posting_ids_and_frequencies(&fixture);
            measure(
                runner,
                case,
                setup.elapsed(),
                BUILD_INVOCATIONS,
                rows,
                || {
                    let index = black_box(fixture.build());
                    oracle::INDEX_TERMS
                        .iter()
                        .map(|term| index.postings(term).map_or(0, Vec::len))
                        .sum()
                },
            );
        }
    }
}

fn replace_document(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "search_index",
        "replacement-128",
        UPDATED_INDEX_ROWS,
        OperationUnit::Document,
    );
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let fixture = oracle::IndexRows::new(UPDATED_INDEX_ROWS);
        let mut index = fixture.build();
        let document = &fixture.ids[0];
        let original = HashMap::from([
            ("common".to_owned(), 1),
            ("shared".to_owned(), 2),
            ("blue".to_owned(), 1),
        ]);
        let replacement = HashMap::from([
            ("common".to_owned(), 1),
            ("shared".to_owned(), 1),
            ("amber".to_owned(), 2),
        ]);
        oracle::should_replace_only_the_selected_documents_postings(
            &mut index,
            &fixture,
            &replacement,
        );
        index.index_term_counts(document, &original);

        runner.measure_counted(configure(case, setup.elapsed(), BATCH_SIZE), || {
            let mut postings_added = 0;
            for terms in [&replacement, &original]
                .into_iter()
                .cycle()
                .take(BATCH_SIZE)
            {
                index.index_term_counts(black_box(document), black_box(terms));
                postings_added += terms
                    .keys()
                    .filter(|term| {
                        black_box(index.postings(term).and_then(|posted| posted.last()))
                            .is_some_and(|(posted, _)| posted == document)
                    })
                    .count();
            }
            CountedBatch::new(as_count(BATCH_SIZE), as_count(postings_added), None)
        });
    }
}

fn merge_overlapping_candidates(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "search_index",
        "overlap-union-128",
        UPDATED_INDEX_ROWS,
        OperationUnit::Candidate,
    );
    if runner.is_enabled(&case) {
        let setup = Instant::now();
        let fixture = oracle::IndexRows::new(UPDATED_INDEX_ROWS);
        let index = fixture.build();
        let terms = ["shared", "blue", "shared", "absent"].map(str::to_owned);
        oracle::should_merge_overlapping_postings_without_duplicates(&index, &fixture, &terms);
        runner.measure_counted(configure(case, setup.elapsed(), BATCH_SIZE), || {
            let count = (0..BATCH_SIZE)
                .map(|_| black_box(index.candidate_documents(black_box(&terms))).len())
                .sum::<usize>();
            let count = as_count(count);
            CountedBatch::new(count, count, Some(count))
        });
    }
}

fn subsystem(workload: &str, scale: &str, rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("{OWNER}/{workload}/{scale}"),
        ),
        unit,
    )
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    setup: Duration,
    invocations: usize,
    operations_per_invocation: usize,
    mut results: impl FnMut() -> usize,
) {
    runner.measure_counted(configure(case, setup, invocations), || {
        let cardinality = (0..invocations).map(|_| results()).sum::<usize>();
        CountedBatch::new(
            as_count(invocations * operations_per_invocation),
            as_count(cardinality),
            None,
        )
    });
}

fn configure(case: StressCase, setup: Duration, invocations: usize) -> StressCase {
    case.parameter("fixture_invocations_per_sample", invocations.to_string())
        .metadata("setup_time_ns", setup.as_nanos().max(1).to_string())
}

fn as_count(value: usize) -> u64 {
    u64::try_from(value).expect("count fits u64")
}

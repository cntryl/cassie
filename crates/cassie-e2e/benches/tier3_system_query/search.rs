//! Embedded ranked search and row-expression scoring over the same corpus.

use std::{cell::Cell, hint::black_box, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_engine::runtime::RuntimeMetricsSnapshot;
use cassie_runtime::{controls::QueryCancellationHandle, QueryResult};
use serde_json::json;

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

#[path = "search/frequent_term.rs"]
mod frequent_term;

#[path = "search/oracles.rs"]
mod oracles;

const TABLE: &str = "bench_search_rows";
const FULLTEXT_INDEX: &str = "bench_search_body_idx";
const COHORT_INDEX: &str = "bench_search_cohort_idx";
const PREFLIGHT_ROWS: u32 = 1_024;
const COHORT: i64 = 7;
const COHORT_ROWS: u64 = 32;
const RANKED_ROWS: u64 = 8;
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const STORAGE_MEMORY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_MEMTABLE_SIZE_BYTES: usize = 512 * 1024 * 1024;
const RANKED: &str = "SELECT _id, snippet(body, $1, 'query') AS excerpt,
    search_score(body, $1, 'query') AS score FROM bench_search_rows
    WHERE search(body, $1, 'query') ORDER BY score DESC, _id ASC LIMIT 32";
const COHORT_SOURCE: &str = "SELECT _id AS doc_id, body FROM bench_search_rows WHERE cohort = $1";
// A search source expression does not request corpus statistics. The bounded
// producer keeps source reads separate from the row-dependent tokenizer work.
const EXPRESSION: &str = "WITH bound_inputs AS MATERIALIZED (
    SELECT _id AS doc_id, body FROM bench_search_rows WHERE cohort = $1
    ) SELECT doc_id, search_score(lower(body), $2) AS score
    FROM bound_inputs ORDER BY doc_id";

#[derive(Clone, Copy)]
enum SearchCase {
    Ranked,
    Expression,
}

impl SearchCase {
    fn declaration(self) -> StressCase {
        let workload = match self {
            Self::Ranked => "search_ranked_query_snippet",
            Self::Expression => "search_tokenizer_score_expression",
        };
        StressCase::new(workload, "100k-search").runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Representative,
                super::FIXTURE_ROWS,
                "tier3_system_query/100k-search",
            ),
            OperationUnit::Query,
        )
    }

    fn sql(self) -> &'static str {
        match self {
            Self::Ranked => RANKED,
            Self::Expression => EXPRESSION,
        }
    }

    fn params(self) -> Vec<Value> {
        match self {
            Self::Ranked => vec![Value::String(r#""alpha the beta" cata* -draft"#.to_owned())],
            Self::Expression => vec![
                Value::Int64(COHORT),
                Value::String("catalog catalog draft".to_owned()),
            ],
        }
    }

    fn rows(self) -> u64 {
        match self {
            Self::Ranked => RANKED_ROWS,
            Self::Expression => COHORT_ROWS,
        }
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    frequent_term::run(runner);
    let cases = [SearchCase::Ranked, SearchCase::Expression];
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|case| runner.is_enabled(&case.declaration()))
        .collect();
    if selected.is_empty() {
        return;
    }

    let started = Instant::now();
    let evidence = preflight(&selected);
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, super::FIXTURE_ROWS);
    let setup_ns = started.elapsed().as_nanos().max(1).to_string();
    for (case, (access, candidates)) in selected.into_iter().zip(evidence) {
        measure(
            runner, &cassie, &session, case, access, candidates, &setup_ns,
        );
    }
    let count = execute(
        &cassie,
        &session,
        "SELECT COUNT(*) FROM bench_search_rows",
        vec![],
    );
    let rows = i64::try_from(super::FIXTURE_ROWS).expect("fixture row count fits BIGINT");
    assert_eq!(count.rows(), &[vec![Value::Int64(rows)]]);
    drop(count);
    assert_eq!(cassie.midge.native_memory_configuration().mode, "memory");
    assert_released(&cassie, &session);
    drop(session);
    cassie.shutdown();
}

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("search benchmark runtime config");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    config.limits.operator_feedback_enabled = false;
    config.limits.adaptive_execution_enabled = false;
    config.storage_memory_budget_bytes = Some(STORAGE_MEMORY_BUDGET_BYTES);
    config.storage_memtable_size_bytes = Some(STORAGE_MEMTABLE_SIZE_BYTES);
    let cassie = Cassie::new_in_memory_with_config(config).expect("open search memory fixture");
    let storage = cassie.midge.native_memory_configuration();
    assert_eq!(storage.mode, "memory");
    assert_eq!(storage.total, STORAGE_MEMORY_BUDGET_BYTES);
    assert_eq!(storage.memtable_limit, STORAGE_MEMTABLE_SIZE_BYTES);
    cassie.startup().expect("start search memory fixture");
    cassie
}

fn seed(cassie: &Cassie, session: &CassieSession, rows: usize) {
    execute(
        cassie,
        session,
        "CREATE TABLE bench_search_rows (body TEXT NOT NULL, cohort BIGINT)",
        vec![],
    );
    for range in bench_document_write_batch_ranges(rows) {
        let count = range.len();
        let docs = range
            .map(|ordinal| {
                let body = match ordinal {
                    0..8 => "Alpha the beta CATALOG",
                    8..16 => "Alpha beta CATALOG",
                    16..24 => "Alpha the beta archive",
                    24..32 => "Alpha the beta CATALOG draft",
                    _ => "notice",
                };
                let cohort = (ordinal < 32).then_some(COHORT);
                (
                    Some(format!("search-{ordinal:06}")),
                    json!({"body": body, "cohort": cohort}),
                )
            })
            .collect();
        let inserted = cassie
            .midge
            .put_fresh_documents(TABLE, docs)
            .expect("seed search rows");
        assert_eq!(inserted.len(), count);
    }
    execute(
        cassie,
        session,
        "CREATE INDEX bench_search_body_idx ON bench_search_rows USING fulltext (body)",
        vec![],
    );
    execute(
        cassie,
        session,
        "CREATE INDEX bench_search_cohort_idx ON bench_search_rows (cohort)",
        vec![],
    );
}

fn preflight(cases: &[SearchCase]) -> Vec<(&'static str, u64)> {
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(
        &cassie,
        &session,
        usize::try_from(PREFLIGHT_ROWS).expect("preflight count fits"),
    );
    let evidence = cases
        .iter()
        .map(|&case| {
            assert_explain(&cassie, &session, case);
            let before = cassie.runtime().snapshot();
            let query = || execute(&cassie, &session, case.sql(), case.params());
            match case {
                SearchCase::Ranked => {
                    oracles::should_rank_only_eligible_documents_and_highlight_the_matching_positions(PREFLIGHT_ROWS, query);
                }
                SearchCase::Expression => {
                    oracles::should_score_row_expressions_by_the_fraction_of_matching_query_tokens(query);
                }
            }
            let candidates = assert_access(&cassie, case, &before, 1);
            assert_released(&cassie, &session);
            let access = match case {
                SearchCase::Ranked => "fulltext_postings",
                SearchCase::Expression => "index_seek",
            };
            (access, candidates)
        })
        .collect();
    drop(session);
    cassie.shutdown();
    evidence
}

fn assert_explain(cassie: &Cassie, session: &CassieSession, case: SearchCase) {
    let (sql, params) = match case {
        SearchCase::Ranked => (case.sql(), case.params()),
        SearchCase::Expression => {
            assert!(EXPRESSION.contains(COHORT_SOURCE));
            (COHORT_SOURCE, vec![Value::Int64(COHORT)])
        }
    };
    let result = execute(cassie, session, &format!("EXPLAIN {sql}"), params);
    let [row] = result.rows() else {
        panic!("expected one EXPLAIN row");
    };
    let [Value::String(plan)] = row.as_slice() else {
        panic!("expected textual EXPLAIN, got {row:?}");
    };
    let collection = cassie.midge.canonical_collection_name(TABLE);
    assert!(plan.contains(&format!("collection={collection}")), "{plan}");
    match case {
        SearchCase::Ranked => {
            // EXPLAIN describes the physical read plan, while ranked posting
            // selection happens at dispatch. The execution counters prove it.
            let indexes = cassie.catalog.list_indexes(&collection);
            let index = cassie.midge.canonical_collection_name(FULLTEXT_INDEX);
            assert!(indexes
                .iter()
                .any(|candidate| cassie.midge.canonical_collection_name(&candidate.name) == index));
        }
        SearchCase::Expression => {
            assert!(plan.contains("access_path=index_seek"), "{plan}");
            assert!(plan.contains("fallback_reason=none"), "{plan}");
            assert!(plan.contains(COHORT_INDEX), "{plan}");
        }
    }
}

fn measure(
    runner: &mut CassieStressRunner,
    cassie: &Cassie,
    session: &CassieSession,
    case: SearchCase,
    access: &str,
    candidates: u64,
    setup_ns: &str,
) {
    let metrics = cassie.clone();
    let storage = cassie.midge.native_memory_configuration();
    let calls = Cell::new(0);
    let before = cassie.runtime().snapshot();
    runner.measure_batch_with_setup(
        case.declaration()
            .parameter("fixture_storage_mode", storage.mode)
            .parameter("storage_memory_budget_bytes", storage.total.to_string())
            .parameter(
                "storage_memtable_size_bytes",
                storage.memtable_limit.to_string(),
            )
            .parameter(
                "fixture_write_batch_rows",
                BENCH_DOCUMENT_WRITE_BATCH_ROWS.to_string(),
            )
            .parameter("query_memory_budget_bytes", QUERY_BUDGET_BYTES.to_string())
            .metadata("setup_time_ns", setup_ns.to_owned())
            .metadata("scope_candidate_count", candidates.to_string())
            .preflight_evidence(access, "none")
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            calls.set(calls.get() + 1);
            (case.params(), QueryCancellationHandle::new())
        },
        |(params, cancellation)| observe(cassie, session, case, params, &cancellation),
    );
    assert_ne!(calls.get(), 0);
    assert_eq!(
        assert_access(cassie, case, &before, calls.get()),
        candidates
    );
    assert_released(cassie, session);
}

fn observe(
    cassie: &Cassie,
    session: &CassieSession,
    case: SearchCase,
    params: Vec<Value>,
    cancellation: &QueryCancellationHandle,
) -> Observation {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            case.sql(),
            params,
            cancellation,
            |result, controls| {
                black_box(result.rows());
                let rows = u64::try_from(result.row_count()).expect("result count fits");
                let peak = controls.peak_query_memory_bytes();
                assert_eq!(rows, case.rows());
                assert!((1..=QUERY_BUDGET_BYTES).contains(&peak));
                let work = controls.statement_work().counts();
                match case {
                    SearchCase::Ranked => {
                        assert_eq!(work.candidates, COHORT_ROWS);
                        assert_eq!(work.results, rows);
                    }
                    SearchCase::Expression => {
                        assert_eq!((work.candidates, work.results), (0, 0));
                    }
                }
                Ok(Observation {
                    rows,
                    peak: u64::try_from(peak).expect("query peak fits"),
                })
            },
        )
        .unwrap_or_else(|error| panic!("execute search statement {}: {error}", case.sql()))
}

struct Observation {
    rows: u64,
    peak: u64,
}

impl BenchmarkObservation for Observation {
    fn cardinality(&self) -> u64 {
        self.rows
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak)
    }
}

fn assert_access(
    cassie: &Cassie,
    case: SearchCase,
    before: &RuntimeMetricsSnapshot,
    calls: u64,
) -> u64 {
    let after = cassie.runtime().snapshot();
    let search = after.search;
    let reads = after.read_paths;
    assert_eq!(reads.collection_scans, before.read_paths.collection_scans);
    assert_eq!(
        search.row_scan_fallback_total,
        before.search.row_scan_fallback_total
    );
    assert_eq!(
        search.retrieval_fallback_reasons,
        before.search.retrieval_fallback_reasons
    );
    let postings = search.posting_reads_total - before.search.posting_reads_total;
    let retrievals =
        search.retrieval_stage_queries_total - before.search.retrieval_stage_queries_total;
    let fetches = search.candidate_row_fetches_total - before.search.candidate_row_fetches_total;
    let executions = search.count - before.search.count;
    let candidates = search.candidate_count_total - before.search.candidate_count_total;
    let results = search.result_count_total - before.search.result_count_total;
    let index_seeks = reads.index_seek_scans - before.read_paths.index_seek_scans;
    match case {
        SearchCase::Ranked => {
            assert_eq!(retrievals, calls);
            assert_eq!(executions, calls);
            assert_eq!(postings, 3 * calls);
            assert_eq!(candidates, COHORT_ROWS * calls);
            assert_eq!(fetches, RANKED_ROWS * calls);
            assert_eq!(results, RANKED_ROWS * calls);
            assert_eq!(index_seeks, 0);
            candidates / calls
        }
        SearchCase::Expression => {
            assert_eq!(
                (executions, retrievals, postings, fetches, candidates, results),
                (0, 0, 0, 0, 0, 0)
            );
            assert_eq!(index_seeks, calls);
            assert_eq!(reads.last_index_scan_mode, "index_seek");
            assert_eq!(
                reads.last_index_scan_collection,
                cassie.midge.canonical_collection_name(TABLE)
            );
            assert_eq!(
                reads.last_index_scan_index,
                cassie.midge.canonical_collection_name(COHORT_INDEX)
            );
            assert_eq!(reads.last_index_scan_rows, COHORT_ROWS);
            reads.last_index_scan_rows
        }
    }
}

fn assert_released(cassie: &Cassie, session: &CassieSession) {
    let snapshot = cassie.runtime().snapshot();
    assert_eq!(snapshot.execution_result_cache.hits, 0);
    assert_eq!(snapshot.query.current_accounted_memory_bytes, 0);
    assert_eq!(snapshot.runtime.running_queries, 0);
    assert_eq!(snapshot.runtime.active_operator_workers, 0);
    assert_eq!(session.transaction_status(), "idle");
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str, params: Vec<Value>) -> QueryResult {
    cassie
        .execute_sql(session, sql, params)
        .unwrap_or_else(|error| panic!("execute search fixture statement {sql}: {error}"))
}

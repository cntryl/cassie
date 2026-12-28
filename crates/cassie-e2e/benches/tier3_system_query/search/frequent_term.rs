//! Ranked retrieval control for a term present in half the documents.

use std::{hint::black_box, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_runtime::controls::QueryCancellationHandle;
use serde_json::json;

use super::{
    assert_released, bench_document_write_batch_ranges, execute, open, QUERY_BUDGET_BYTES,
};

const LIMIT: u32 = 10;
const QUERIES_PER_BATCH: usize = 2;

const TABLE: &str = "bench_frequent_term_rows";
const TERM: &str = "catalog";
const WORDS: usize = 32;
// The specialized ranker orders score ties by document ID. A second SQL
// sort key would select a different execution path. The two-argument forms
// use Terms syntax and select the single-term indexed path.
const RANKED: &str = "SELECT _id, search_score(body, $1) AS score \
    FROM bench_frequent_term_rows WHERE search(body, $1) \
    ORDER BY score DESC LIMIT 10";

fn expected_id(rank: u32) -> String {
    format!("frequent-{:06}", rank * 2)
}

fn assert_ranked_rows(rows: &[Vec<Value>], documents: u32) {
    // Every matching document has the same length and one occurrence. With
    // avgdl = dl the BM25 length norm is one and the TF multiplier is one.
    let total = f64::from(documents);
    let frequency = total / 2.0;
    let expected_score = (1.0 + (total - frequency + 0.5) / (frequency + 0.5)).ln();
    assert_eq!(rows.len(), usize::try_from(LIMIT).expect("limit fits"));
    for (row, rank) in rows.iter().zip(0..LIMIT) {
        let [Value::String(id), Value::Float64(score)] = row.as_slice() else {
            panic!("expected document ID and BM25 score, got {row:?}");
        };
        assert_eq!(id, &expected_id(rank));
        assert!((score - expected_score).abs() < 1e-12, "score for {id}");
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    let scale = "100k-search";
    let documents = 100_000_u32;
    let row_count = usize::try_from(documents).expect("fixture count fits");
    let case = StressCase::new("search_ranked_half_corpus", scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            row_count,
            format!("tier3_system_query/{scale}"),
        ),
        OperationUnit::Query,
    );
    if !runner.is_enabled(&case) {
        return;
    }

    let started = Instant::now();
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, row_count);
    let setup_ns = started.elapsed().as_nanos().max(1);
    let before = cassie.runtime().snapshot();
    let observed = observe(
        &cassie,
        &session,
        documents,
        parameters(),
        &QueryCancellationHandle::new(),
    );
    let after = cassie.runtime().snapshot();
    // Candidate reporting uses the runtime delta over the full timed sample.
    // The runner divides that delta by the number of completed queries.
    assert_eq!(
        after.search.candidate_count_total - before.search.candidate_count_total,
        observed.candidates
    );
    assert!(after.search.posting_reads_total > before.search.posting_reads_total);
    assert_eq!(
        after.search.row_scan_fallback_total,
        before.search.row_scan_fallback_total
    );
    assert_eq!(
        after.read_paths.collection_scans,
        before.read_paths.collection_scans
    );
    assert_released(&cassie, &session);

    let evidence = cassie.clone();
    let storage = cassie.midge.native_memory_configuration();
    runner.measure_batch_with_setup(
        case.parameter("fixture_storage_mode", storage.mode)
            .parameter("query_memory_budget_bytes", QUERY_BUDGET_BYTES.to_string())
            .parameter("storage_memory_budget_bytes", storage.total.to_string())
            .parameter(
                "storage_memtable_size_bytes",
                storage.memtable_limit.to_string(),
            )
            .metadata("fixture_matching_documents", (documents / 2).to_string())
            .metadata("fixture_words_per_document", WORDS.to_string())
            .metadata("limit", LIMIT.to_string())
            .metadata("setup_time_ns", setup_ns.to_string())
            .metadata("scope_candidate_count", observed.candidates.to_string())
            .preflight_evidence("fulltext_postings", "none")
            .runtime_evidence(move || evidence.metrics()),
        u64::try_from(QUERIES_PER_BATCH).expect("batch query count fits"),
        || [(); QUERIES_PER_BATCH].map(|()| (parameters(), QueryCancellationHandle::new())),
        |inputs| {
            // Each query checks the same candidate count. Report the highest
            // per-query memory peak observed in this batch.
            inputs
                .into_iter()
                .map(|(params, cancellation)| {
                    observe(&cassie, &session, documents, params, &cancellation)
                })
                .max_by_key(|query| query.peak)
                .expect("batch contains queries")
        },
    );
    assert_released(&cassie, &session);
    drop(session);
    cassie.shutdown();
}

fn seed(cassie: &Cassie, session: &CassieSession, rows: usize) {
    execute(
        cassie,
        session,
        "CREATE TABLE bench_frequent_term_rows (body TEXT NOT NULL)",
        vec![],
    );
    let suffix = " archive".repeat(WORDS - 1);
    let matching = format!("{TERM}{suffix}");
    let nonmatching = format!("notice{suffix}");
    for range in bench_document_write_batch_ranges(rows) {
        let count = range.len();
        let documents = range
            .map(|ordinal| {
                let body = if ordinal % 2 == 0 {
                    &matching
                } else {
                    &nonmatching
                };
                (
                    Some(format!("frequent-{ordinal:06}")),
                    json!({"body": body}),
                )
            })
            .collect();
        let inserted = cassie
            .midge
            .put_fresh_documents(TABLE, documents)
            .expect("seed frequent-term rows");
        assert_eq!(inserted.len(), count);
    }
    execute(
        cassie,
        session,
        "CREATE INDEX bench_frequent_term_idx ON bench_frequent_term_rows USING fulltext (body)",
        vec![],
    );
}

fn parameters() -> Vec<Value> {
    vec![Value::String(TERM.to_owned())]
}

fn observe(
    cassie: &Cassie,
    session: &CassieSession,
    documents: u32,
    params: Vec<Value>,
    cancellation: &QueryCancellationHandle,
) -> Observation {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            RANKED,
            params,
            cancellation,
            |result, controls| {
                assert_ranked_rows(black_box(result.rows()), documents);
                let peak = controls.peak_query_memory_bytes();
                assert!((1..=QUERY_BUDGET_BYTES).contains(&peak));
                let candidates = controls.statement_work().counts().candidates;
                assert_eq!(candidates, u64::from(documents / 2));
                Ok(Observation {
                    candidates,
                    peak: u64::try_from(peak).expect("memory peak fits"),
                })
            },
        )
        .expect("rank frequent term at fixed LIMIT")
}

struct Observation {
    candidates: u64,
    peak: u64,
}

impl BenchmarkObservation for Observation {
    fn cardinality(&self) -> u64 {
        u64::from(LIMIT)
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak)
    }
}

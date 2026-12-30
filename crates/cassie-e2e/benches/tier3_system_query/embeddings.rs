//! Embedded coverage of source-derived local embedding writes.

use std::cell::Cell;
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{
    CassieRuntimeConfig, EmbeddingsRuntimeConfig, ExecutionResultCacheEnabled, LocalRuntimeConfig,
};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_runtime::{controls::QueryCancellationHandle, QueryResult};
use serde_json::{json, Value as Json};

#[path = "../../../cassie-embeddings/benches/local_embedding_kernel/reference.rs"]
mod reference;

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

const MODEL: &str = "cassie-benchmark-local-v1";
const DIMENSIONS: usize = 768;
const TABLE: &str = "embedding_source_documents";
const LOOKUP_ID: &str = "source-0";
// Each update selects the row to collect the source text, then selects it again
// when the statement reruns with the embedding obtained outside the write gates.
const KEYED_SELECTIONS_PER_UPDATE: u64 = 2;
const UPDATE: &str =
    "UPDATE embedding_source_documents SET body = $1 WHERE _id = 'source-0' RETURNING embedding";
const CHECK_UPDATE: &str =
    "UPDATE embedding_source_documents SET body = $1 WHERE _id = $2 RETURNING embedding";
const COUNT_ROWS: &str = "SELECT COUNT(*) FROM embedding_source_documents";
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const STORAGE_MEMORY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_MEMTABLE_SIZE_BYTES: usize = 512 * 1024 * 1024;
const SHORT_SOURCE: &str = "customer projection checkpoint";
const SOURCE_FRAGMENT: &str = "café pricing projections and checkout events. ";

pub(super) fn run(runner: &mut CassieStressRunner) {
    let short = case("embedding_source_update_short", "100k-embedding-short");
    let long = case("embedding_source_update_long", "100k-embedding-long");
    if !runner.is_enabled(&short) && !runner.is_enabled(&long) {
        return;
    }

    let started = Instant::now();
    let sources = [
        (short, SHORT_SOURCE.to_owned()),
        (long, SOURCE_FRAGMENT.repeat(96)),
    ];
    preflight(runner, &sources);

    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, super::FIXTURE_ROWS);
    assert_row_count(&cassie, &session);
    let last = super::FIXTURE_ROWS - 1;
    assert_unmodified_row(&cassie, &format!("source-{last}"), last);
    let setup_time_ns = started.elapsed().as_nanos().to_string();

    for (case, input) in sources {
        if runner.is_enabled(&case) {
            let case = case.metadata("setup_time_ns", setup_time_ns.clone());
            measure(runner, case, &cassie, &session, &input);
        }
    }

    assert_row_count(&cassie, &session);
    assert_unmodified_row(&cassie, LOOKUP_ID, 0);
    assert_unmodified_row(&cassie, &format!("source-{last}"), last);
    let snapshot = cassie.runtime().snapshot();
    assert_eq!(snapshot.execution_result_cache.hits, 0);
    assert_eq!(snapshot.query.current_accounted_memory_bytes, 0);
    assert_eq!(snapshot.runtime.running_queries, 0);
    assert_eq!(session.transaction_status(), "idle");
    drop(session);
    cassie.shutdown();
}

fn case(workload: &str, scale: &str) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            super::FIXTURE_ROWS,
            "tier3_system_query/100k-embedding-update",
        ),
        OperationUnit::Statement,
    )
}

fn preflight(runner: &CassieStressRunner, inputs: &[(StressCase, String)]) {
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, 2);
    for (case, input) in inputs {
        if runner.is_enabled(case) {
            should_return_the_reference_document_embedding(&cassie, &session, input);
        }
    }
    drop(session);
    cassie.shutdown();
}

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("embedding benchmark runtime config");
    config.embeddings = EmbeddingsRuntimeConfig::Local(LocalRuntimeConfig {
        model: MODEL.to_owned(),
        dimensions: DIMENSIONS,
    });
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    config.storage_memory_budget_bytes = Some(STORAGE_MEMORY_BUDGET_BYTES);
    config.storage_memtable_size_bytes = Some(STORAGE_MEMTABLE_SIZE_BYTES);
    let cassie = Cassie::new_in_memory_with_config(config).expect("open embedding memory fixture");
    let storage = cassie.midge.native_memory_configuration();
    assert_eq!(storage.mode, "memory");
    assert_eq!(storage.total, STORAGE_MEMORY_BUDGET_BYTES);
    assert_eq!(storage.memtable_limit, STORAGE_MEMTABLE_SIZE_BYTES);
    cassie.startup().expect("start embedding memory fixture");
    cassie
}

fn seed(cassie: &Cassie, session: &CassieSession, rows: usize) {
    execute(
        cassie,
        session,
        "CREATE EXTENSION IF NOT EXISTS vector VERSION '0.8.7'",
    );
    execute(
        cassie,
        session,
        &format!("CREATE TABLE {TABLE} (ordinal BIGINT NOT NULL, body TEXT, embedding VECTOR({DIMENSIONS}))"),
    );

    // The provider is activated by a source write. Seed ordinary rows without a source first.
    for range in bench_document_write_batch_ranges(rows) {
        let count = range.len();
        let documents = range
            .map(|ordinal| {
                (
                    Some(format!("source-{ordinal}")),
                    json!({ "ordinal": ordinal }),
                )
            })
            .collect();
        let inserted = cassie
            .midge
            .put_fresh_documents(TABLE, documents)
            .expect("load fresh embedding fixture rows");
        assert_eq!(inserted.len(), count);
    }

    execute(
        cassie,
        session,
        "CREATE INDEX embedding_source_idx ON embedding_source_documents USING vector (embedding) WITH (source_field = body, index_type = bruteforce, metric = l2)",
    );
    let index = cassie
        .catalog
        .get_vector_index(TABLE, "embedding")
        .expect("source vector index");
    assert_eq!(index.source_field, "body");
    assert_eq!(index.metadata.provider, "local");
    assert_eq!(index.metadata.model, MODEL);
    assert_eq!(index.metadata.dimensions, DIMENSIONS);
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    cassie: &Cassie,
    session: &CassieSession,
    input: &str,
) {
    let metrics = Cassie::clone(cassie);
    let storage = cassie.midge.native_memory_configuration();
    let count = Cell::new(0_u64);
    let paths_before = read_paths(cassie);
    runner.measure_batch_with_setup(
        case.parameter("dimensions", DIMENSIONS.to_string())
            .parameter("input_bytes", input.len().to_string())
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
            .parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string())
            .parameter("fixture_transaction", "rollback_per_update")
            .metadata("command_tag", "UPDATE 1")
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            if count.get() != 0 {
                execute(cassie, session, "ROLLBACK");
            }
            execute(cassie, session, "BEGIN");
            count.set(count.get() + 1);
            (
                vec![Value::String(input.to_owned())],
                QueryCancellationHandle::new(),
            )
        },
        |(params, cancellation)| update(cassie, session, params, &cancellation),
    );

    assert_ne!(
        count.get(),
        0,
        "selected fixture executes the source update"
    );
    execute(cassie, session, "ROLLBACK");
    let paths_after = read_paths(cassie);
    assert_eq!(
        paths_after,
        (
            paths_before.0 + count.get() * KEYED_SELECTIONS_PER_UPDATE,
            paths_before.1,
        )
    );
    assert_unmodified_row(cassie, LOOKUP_ID, 0);
}

fn update(
    cassie: &Cassie,
    session: &CassieSession,
    params: Vec<Value>,
    cancellation: &QueryCancellationHandle,
) -> UpdateObservation {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            UPDATE,
            params,
            cancellation,
            |result, controls| {
                std::hint::black_box(returned_components(&result));
                let peak = controls.peak_query_memory_bytes();
                assert!(peak <= QUERY_BUDGET_BYTES);
                Ok(UpdateObservation(
                    u64::try_from(peak).expect("query peak fits u64"),
                ))
            },
        )
        .expect("execute fixture source update")
}

struct UpdateObservation(u64);

impl BenchmarkObservation for UpdateObservation {
    fn cardinality(&self) -> u64 {
        1
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.0)
    }
}

fn should_return_the_reference_document_embedding(
    cassie: &Cassie,
    session: &CassieSession,
    input: &str,
) {
    // Arrange
    let expected = reference::coordinates(MODEL, "document", input, DIMENSIONS)
        .into_iter()
        .map(Json::from)
        .collect::<Vec<_>>();
    let args = vec![
        Value::String(input.to_owned()),
        Value::String(LOOKUP_ID.to_owned()),
    ];
    let paths_before = read_paths(cassie);
    execute(cassie, session, "BEGIN");

    // Act
    let result = cassie
        .execute_sql(session, CHECK_UPDATE, args)
        .expect("source update returns a generated embedding");
    execute(cassie, session, "ROLLBACK");

    // Assert
    assert_eq!(returned_components(&result), expected.as_slice());
    let paths_after = read_paths(cassie);
    assert_eq!(
        paths_after,
        (paths_before.0 + KEYED_SELECTIONS_PER_UPDATE, paths_before.1)
    );
    assert_unmodified_row(cassie, LOOKUP_ID, 0);
    assert_eq!(session.transaction_status(), "idle");
}

fn returned_components(result: &QueryResult) -> &[Json] {
    assert_eq!(result.command(), "UPDATE 1");
    assert_eq!(result.row_count(), 1);
    let rows = result.rows();
    let [Value::Json(Json::Array(components))] = rows[0].as_slice() else {
        panic!("UPDATE RETURNING embedding must contain one JSON vector");
    };
    assert_eq!(components.len(), DIMENSIONS);
    components
}

fn read_paths(cassie: &Cassie) -> (u64, u64) {
    let metrics = cassie.metrics();
    let read = |counter| {
        metrics["read_paths"][counter]
            .as_u64()
            .expect("embedded update read-path metric")
    };
    (
        read("dml_keyed_row_lookups_total"),
        read("dml_full_scan_total"),
    )
}

fn assert_unmodified_row(cassie: &Cassie, id: &str, ordinal: usize) {
    let document = cassie
        .midge
        .get_document(TABLE, id)
        .expect("read unchanged source row")
        .expect("find source fixture row");
    assert_eq!(document.payload["ordinal"], json!(ordinal));
    assert!(document.payload["body"].is_null());
    assert!(document.payload["embedding"].is_null());
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str) -> QueryResult {
    cassie
        .execute_sql(session, sql, Vec::new())
        .expect("execute embedding fixture statement")
}

fn assert_row_count(cassie: &Cassie, session: &CassieSession) {
    let count = execute(cassie, session, COUNT_ROWS);
    let expected = i64::try_from(super::FIXTURE_ROWS).expect("row count fits bigint");
    assert_eq!(count.rows(), &[vec![Value::Int64(expected)]]);
}

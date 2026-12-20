//! Embedded row-dependent expression evaluation through the SQL engine.

use std::{cell::Cell, hint::black_box, time::Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::{DataType, Value};
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_core::types::extended::ExtendedType;
use cassie_runtime::{controls::QueryCancellationHandle, QueryResult};
use serde_json::{json, Value as Json};

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

const COHORT: i64 = 7;
const COHORT_ROWS: usize = 256;
const MIXED_ROWS: usize = 3;
const TABLE: &str = "bench_expression_rows";
const INDEX: &str = "expression_cohort_idx";
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const STORAGE_MEMORY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_MEMTABLE_SIZE_BYTES: usize = 512 * 1024 * 1024;
// The materialized producer uses a scalar index with plain columns. Its
// consumers exercise expressions and grouping on the bound input relation.
const SOURCE_SQL: &str = "SELECT ordinal, amount, picture, label, bucket, posted, pending_amount
        FROM bench_expression_rows WHERE cohort = $1";
const NUMERIC: &str = "WITH bound_inputs AS MATERIALIZED (
    SELECT ordinal, amount, picture, label, bucket, posted, pending_amount
        FROM bench_expression_rows WHERE cohort = $1
    )
    SELECT ordinal, to_number(amount, picture) AS parsed_amount
    FROM bound_inputs ORDER BY ordinal";
const MIXED: &str = "WITH bound_inputs AS MATERIALIZED (
    SELECT ordinal, amount, picture, label, bucket, posted, pending_amount
        FROM bench_expression_rows WHERE cohort = $1
    )
    SELECT COALESCE(bucket, 'unknown') AS region,
    SUM(CASE WHEN posted THEN to_number(COALESCE(pending_amount, amount), picture)
         ELSE CAST(0 AS NUMERIC) END) AS total, COUNT(*)
    FROM bound_inputs WHERE label LIKE 'sale-%'
    GROUP BY COALESCE(bucket, 'unknown') ORDER BY region";

pub(super) fn run(runner: &mut CassieStressRunner) {
    let cases = [
        (case("expression_numeric_sql"), NUMERIC, COHORT_ROWS),
        (case("expression_mixed_sql"), MIXED, MIXED_ROWS),
    ];
    if !cases.iter().any(|(case, _, _)| runner.is_enabled(case)) {
        return;
    }

    let started = Instant::now();
    let observed_scopes = preflight(runner, &cases);
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, super::FIXTURE_ROWS);
    assert_fixture(&cassie, &session);
    assert_index_plan(&cassie, &session);
    let setup_ns = started.elapsed().as_nanos().max(1).to_string();

    for ((case, sql, rows), scope) in cases.into_iter().zip(observed_scopes) {
        if let Some(scope_candidates) = scope {
            measure(
                runner,
                case.metadata("setup_time_ns", setup_ns.clone())
                    .metadata("scope_candidate_count", scope_candidates.to_string()),
                &cassie,
                &session,
                sql,
                rows,
            );
        }
    }
    assert_fixture(&cassie, &session);
    assert_released(&cassie, &session);
    drop(session);
    cassie.shutdown();
}

fn case(workload: &str) -> StressCase {
    StressCase::new(workload, "100k-expressions").runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            super::FIXTURE_ROWS,
            "tier3_system_query/100k-expressions",
        ),
        OperationUnit::Query,
    )
}

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("expression benchmark runtime config");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    config.storage_memory_budget_bytes = Some(STORAGE_MEMORY_BUDGET_BYTES);
    config.storage_memtable_size_bytes = Some(STORAGE_MEMTABLE_SIZE_BYTES);
    let cassie = Cassie::new_in_memory_with_config(config).expect("open memory fixture");
    let storage = cassie.midge.native_memory_configuration();
    assert_eq!(storage.mode, "memory");
    assert_eq!(storage.total, STORAGE_MEMORY_BUDGET_BYTES);
    assert_eq!(storage.memtable_limit, STORAGE_MEMTABLE_SIZE_BYTES);
    cassie.startup().expect("start expression memory fixture");
    cassie
}

fn seed(cassie: &Cassie, session: &CassieSession, rows: usize) {
    execute(
        cassie,
        session,
        "CREATE TABLE bench_expression_rows (
            ordinal BIGINT NOT NULL, cohort BIGINT NOT NULL, amount TEXT NOT NULL,
            picture TEXT NOT NULL, label TEXT NOT NULL, bucket TEXT, posted BOOLEAN NOT NULL,
            pending_amount TEXT
        )",
        Vec::new(),
    );
    for range in bench_document_write_batch_ranges(rows) {
        let count = range.len();
        let docs = range
            .map(|ordinal| (Some(format!("expression-{ordinal}")), fixture_row(ordinal)))
            .collect();
        let inserted = cassie
            .midge
            .put_fresh_documents(TABLE, docs)
            .expect("write fresh expression rows");
        assert_eq!(inserted.len(), count);
    }
    execute(
        cassie,
        session,
        "CREATE INDEX expression_cohort_idx ON bench_expression_rows(cohort)",
        Vec::new(),
    );
}

fn fixture_row(ordinal: usize) -> Json {
    let whole = 1 + ordinal % 191;
    let cents = ordinal % 100;
    let sign = if matches!(ordinal % 4, 1 | 2) {
        '-'
    } else {
        '+'
    };
    let picture = if ordinal.is_multiple_of(2) {
        "999D99S"
    } else {
        "999.99S"
    };
    let bucket = [Some("east"), Some("west"), None][ordinal % 3];
    let posted = ordinal % 8 != 3;
    let label = match ordinal % 8 {
        7 => "skip",
        0 | 2 | 4 | 6 => "sale-é",
        _ => "sale-local",
    };
    let pending = match ordinal % 8 {
        2 => Some(format!("{}.{cents:02}{sign}", whole + 1)),
        3 => Some("awaiting clearance".to_owned()),
        _ => None,
    };
    json!({
        "ordinal": ordinal,
        "cohort": ordinal / COHORT_ROWS,
        "amount": format!("{whole}.{cents:02}{sign}"),
        "picture": picture,
        "label": label,
        "bucket": bucket,
        "posted": posted,
        "pending_amount": pending,
    })
}

fn preflight(runner: &CassieStressRunner, cases: &[(StressCase, &str, usize)]) -> Vec<Option<u64>> {
    let cassie = open();
    let session = cassie.create_session("root", None);
    let cohorts = usize::try_from(COHORT + 2).expect("disposable fixture cohort count");
    seed(&cassie, &session, cohorts * COHORT_ROWS);
    assert_index_plan(&cassie, &session);
    let observed_scopes = cases
        .iter()
        .map(|(case, sql, _)| {
            if !runner.is_enabled(case) {
                return None;
            }
            assert!(
                sql.contains(SOURCE_SQL),
                "query uses the explained producer"
            );
            let before = read_counts(&cassie);
            let query = || execute(&cassie, &session, sql, bound_cohort());
            if *sql == NUMERIC {
                should_return_every_bound_numeric_projection(query);
            } else {
                should_group_only_filtered_rows_with_guarded_numeric_inputs(query);
            }
            let scope = assert_index_execution(&cassie, before, 1);
            assert_released(&cassie, &session);
            Some(scope)
        })
        .collect();
    drop(session);
    cassie.shutdown();
    observed_scopes
}

fn assert_index_plan(cassie: &Cassie, session: &CassieSession) {
    let result = execute(
        cassie,
        session,
        &format!("EXPLAIN {SOURCE_SQL}"),
        bound_cohort(),
    );
    let [row] = result.rows() else {
        panic!("expected a single textual EXPLAIN row");
    };
    let [Value::String(plan)] = row.as_slice() else {
        panic!("expected a textual EXPLAIN plan, got {row:?}");
    };
    assert!(plan.contains("access_path=index_seek"), "{plan}");
    assert!(plan.contains("fallback_reason=none"), "{plan}");
    assert!(plan.contains(INDEX), "{plan}");
}

fn bound_cohort() -> Vec<Value> {
    vec![Value::Int64(COHORT)]
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    expected_rows: usize,
) {
    let metrics = Cassie::clone(cassie);
    let storage = cassie.midge.native_memory_configuration();
    let count = Cell::new(0_u64);
    let before = read_counts(cassie);
    runner.measure_batch_with_setup(
        case.parameter("fixture_storage_mode", storage.mode)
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
            .parameter("bound_cohort", COHORT.to_string())
            .preflight_evidence("index_seek", "none")
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            count.set(count.get() + 1);
            (bound_cohort(), QueryCancellationHandle::new())
        },
        |(params, cancellation)| {
            observe_query(cassie, session, sql, expected_rows, params, &cancellation)
        },
    );
    assert_ne!(count.get(), 0);
    assert_index_execution(cassie, before, count.get());
    assert_released(cassie, session);
}

fn observe_query(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    expected_rows: usize,
    params: Vec<Value>,
    cancellation: &QueryCancellationHandle,
) -> QueryObservation {
    cassie
        .execute_sql_with_cancellation_converted(
            session,
            sql,
            params,
            cancellation,
            |result, controls| {
                black_box(result.rows());
                let rows = result.row_count();
                let peak = controls.peak_query_memory_bytes();
                assert_eq!(rows, expected_rows);
                assert!((1..=QUERY_BUDGET_BYTES).contains(&peak));
                Ok(QueryObservation {
                    rows: u64::try_from(rows).expect("result count"),
                    peak: u64::try_from(peak).expect("query peak"),
                })
            },
        )
        .unwrap_or_else(|error| panic!("execute expression query {sql}: {error}"))
}

struct QueryObservation {
    rows: u64,
    peak: u64,
}

impl BenchmarkObservation for QueryObservation {
    fn cardinality(&self) -> u64 {
        self.rows
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.peak)
    }
}

fn read_counts(cassie: &Cassie) -> (u64, u64) {
    let read = cassie.runtime().snapshot().read_paths;
    (read.index_seek_scans, read.collection_scans)
}

fn assert_index_execution(cassie: &Cassie, before: (u64, u64), calls: u64) -> u64 {
    let read = cassie.runtime().snapshot().read_paths;
    assert_eq!(read.index_seek_scans, before.0 + calls);
    assert_eq!(read.collection_scans, before.1);
    assert_eq!(
        read.last_index_scan_collection,
        cassie.midge.canonical_collection_name(TABLE)
    );
    assert_eq!(
        read.last_index_scan_index,
        cassie.midge.canonical_collection_name(INDEX)
    );
    assert_eq!(read.last_index_scan_mode, "index_seek");
    assert_eq!(
        read.last_index_scan_rows,
        u64::try_from(COHORT_ROWS).expect("cohort count")
    );
    read.last_index_scan_rows
}

fn assert_fixture(cassie: &Cassie, session: &CassieSession) {
    let count = execute(
        cassie,
        session,
        "SELECT COUNT(*) FROM bench_expression_rows",
        Vec::new(),
    );
    let rows = i64::try_from(super::FIXTURE_ROWS).expect("fixture size fits BIGINT");
    assert_eq!(count.rows(), &[vec![Value::Int64(rows)]]);
    for ordinal in [0, super::FIXTURE_ROWS - 1] {
        let document = cassie
            .midge
            .get_document(TABLE, &format!("expression-{ordinal}"))
            .expect("read fixture boundary")
            .expect("boundary document exists");
        assert_eq!(document.payload, fixture_row(ordinal));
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
        .unwrap_or_else(|error| panic!("execute expression fixture statement {sql}: {error}"))
}

fn should_return_every_bound_numeric_projection(execute: impl FnOnce() -> QueryResult) {
    // Arrange
    let first = COHORT * i64::try_from(COHORT_ROWS).expect("cohort size fits BIGINT");
    let expected: Vec<_> = (first..first + i64::try_from(COHORT_ROWS).expect("cohort size fits"))
        .map(|ordinal| {
            let whole = 1 + ordinal % 191;
            let cents = ordinal % 100;
            let prefix = if matches!(ordinal % 4, 1 | 2) {
                "-"
            } else {
                ""
            };
            (ordinal, format!("{prefix}{whole}.{cents:02}"))
        })
        .collect();

    // Act
    let result = execute();

    // Assert
    let [ordinal_column, amount_column] = result.columns() else {
        panic!("expected two projection columns");
    };
    assert_eq!(ordinal_column.type_oid, DataType::BigInt.type_oid());
    assert_eq!(
        amount_column.type_oid,
        DataType::Extended(ExtendedType::Numeric(None)).type_oid()
    );
    assert_eq!(result.row_count(), expected.len());
    for (row, (ordinal, expected)) in result.rows().iter().zip(expected) {
        let [Value::Int64(actual_ordinal), Value::String(actual)] = row.as_slice() else {
            panic!("expected BIGINT ordinal and NUMERIC amount, got {row:?}");
        };
        assert_eq!(*actual_ordinal, ordinal);
        assert_eq!(actual, &expected);
    }
}

fn should_group_only_filtered_rows_with_guarded_numeric_inputs(
    execute: impl FnOnce() -> QueryResult,
) {
    // Arrange
    // Integer cents, independently summed for ordinals 1792 through 2047.
    let expected = [
        ("east", "-2110.77", 75),
        ("unknown", "-2086.44", 74),
        ("west", "-2172.23", 75),
    ];

    // Act
    let result = execute();

    // Assert
    let [region_column, total_column, count_column] = result.columns() else {
        panic!("expected three group result columns");
    };
    assert_eq!(region_column.type_oid, DataType::Text.type_oid());
    assert_eq!(
        total_column.type_oid,
        DataType::Extended(ExtendedType::Numeric(None)).type_oid()
    );
    assert_eq!(count_column.type_oid, DataType::BigInt.type_oid());
    assert_eq!(result.row_count(), MIXED_ROWS);
    for (row, (region, total, count)) in result.rows().iter().zip(expected) {
        let [Value::String(actual_region), Value::String(actual_total), Value::Int64(actual_count)] =
            row.as_slice()
        else {
            panic!("expected TEXT region, NUMERIC total and BIGINT count, got {row:?}");
        };
        assert_eq!(actual_region, region);
        assert_eq!(actual_total, total);
        assert_eq!(*actual_count, count);
    }
}

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use serde::Serialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Barrier;
use tokio::task::{JoinHandle, JoinSet};
use tokio_postgres::{Client, SimpleQueryMessage};

use super::workloads::pgwire_listener::{PgwireClientConfig, PgwireListener};
use super::{performance_benchmarks, stress, workloads, FIXTURE_ROWS};

#[path = "mixed_admission/observed.rs"]
mod observed;

const WORKLOAD: &str = "mixed_admission";
const SCALE: &str = "10k-mixed";
const RECEIPT_FILE: &str = "tier4-integration-pgwire-mixed-admission.json";
const WORKERS: usize = 1;
const MEMORY_BYTES: usize = 256 * 1024 * 1024;
const POINT_CLIENTS: usize = 6;
const SCAN_CLIENTS: usize = 2;
const CLIENTS: usize = POINT_CLIENTS + SCAN_CLIENTS;
const REQUESTS_PER_CLIENT: usize = 16;
const CALIBRATION_ARMS: usize = 3;

#[derive(Clone, Copy)]
struct Query {
    name: &'static str,
    sql: &'static str,
    expected: [&'static str; 2],
}

const POINT: Query = Query {
    name: "point",
    sql: "SELECT id, title FROM bench_documents WHERE id = 'doc-17'",
    expected: ["doc-17", "title-1"],
};
const SCAN_AGGREGATE: Query = Query {
    name: "scan_aggregate",
    sql: "SELECT COUNT(*), SUM(score) FROM bench_documents WHERE body LIKE 'alpha%'",
    // Every third seed row matches. The scores cycle modulo 100.
    expected: ["3334", "165033"],
};

/// Refs #1874. Check the fixture oracle once per client before measurement, and check
/// every measured result with the same assertion after stopping that client's timer.
async fn checked_query(client: &Client, query: Query) -> u128 {
    // Arrange
    let started = Instant::now();

    // Act
    let messages = client.simple_query(query.sql).await.expect(query.name);
    let elapsed = started.elapsed().as_nanos();

    // Assert
    let mut rows = messages.iter().filter_map(|message| match message {
        SimpleQueryMessage::Row(row) => Some(row),
        _ => None,
    });
    let row = rows
        .next()
        .expect("mixed admission query must return one row");
    assert!(rows.next().is_none(), "{} returned extra rows", query.name);
    assert_eq!(
        row.len(),
        query.expected.len(),
        "{} column count",
        query.name
    );
    for (column, expected) in query.expected.into_iter().enumerate() {
        assert_eq!(
            row.get(column),
            Some(expected),
            "{} column {column}",
            query.name
        );
    }
    elapsed
}

pub(super) fn declared_case() -> stress::StressCase {
    stress::StressCase::new(WORKLOAD, SCALE).runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Integration,
            FIXTURE_ROWS,
            "tier4_integration_pgwire/mixed_admission/10k",
        ),
        stress::OperationUnit::Query,
    )
}

pub(super) fn measure(runner: &mut stress::CassieStressRunner, case: stress::StressCase) {
    let setup_started = Instant::now();
    workloads::configure_benchmark_environment();
    let incoming = CassieRuntimeConfig::from_env().expect("mixed admission config");
    let mut config = workloads::resolve_tier4_fixture_config(incoming);
    config.limits.max_query_workers = WORKERS;
    config.limits.parallel_scan_workers = WORKERS;
    config.limits.parallel_aggregation_workers = WORKERS;
    config.limits.parallel_scoring_workers = WORKERS;
    config.limits.query_memory_budget_bytes = MEMORY_BYTES;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(MEMORY_BYTES);
    let fixture = workloads::scalar_context_in_dir_with_config(
        workloads::benchmark_data_dir("tier4-pgwire-mixed-admission"),
        FIXTURE_ROWS,
        MEMORY_BYTES,
        FIXTURE_ROWS,
        config.clone(),
        |_| {},
    )
    .expect("mixed admission fixture");
    let runtime = workloads::runtime();
    let (mut listener, clients) = runtime.block_on(connect_clients(&fixture, &config));
    let point_plan = explain(&fixture, POINT);
    let scan_plan = explain(&fixture, SCAN_AGGREGATE);
    let setup_time_ns = setup_started.elapsed().as_nanos().to_string();
    let client_receipts = runtime.block_on(capture_arms(&fixture.cassie, &clients));
    let has_feature_counters = client_receipts[0]["boundary_before"]["pgwire"]
        .get("query_worker_admission")
        .is_some();
    let receipt = json!({
        "scenario_id": "perf.pgwire.mixed_admission.10k-mixed",
        "scale": SCALE,
        "source_sha": std::env::var("GITHUB_SHA").ok(),
        "run_id": std::env::var("CASSIE_BENCH_RUN_ID").ok(),
        "protocol": "tokio-postgres simple Query over authenticated loopback TCP",
        "fixture_rows": FIXTURE_ROWS,
        "storage_mode": std::env::var("CASSIE_STORAGE_MODE").ok(),
        "query_workers": WORKERS,
        "parallel_operator_workers": WORKERS,
        "per_query_memory_bytes": MEMORY_BYTES,
        "shared_query_memory_bytes": MEMORY_BYTES,
        "point_clients": POINT_CLIENTS,
        "scan_clients": SCAN_CLIENTS,
        "requests_per_client_per_arm": REQUESTS_PER_CLIENT,
        "arm_design": "identical closed-loop workload on the same warmed process and connections",
        "client_latency_ns": "simple_query wall time through receipt of its response",
        "per_client_server_wait": "unavailable because runtime counters are process-wide",
        "feature_admission_counters": if has_feature_counters {
            "process-wide query_worker_admission captured at each arm boundary"
        } else {
            "unavailable in this build because replay-benchmark-observation is disabled"
        },
        "queries": {
            "point": {"sql": POINT.sql, "expected_row": POINT.expected, "explain": point_plan},
            "scan_aggregate": {
                "sql": SCAN_AGGREGATE.sql,
                "expected_row": SCAN_AGGREGATE.expected,
                "explain": scan_plan
            }
        },
        "arms": client_receipts,
    });
    write_receipt(RECEIPT_FILE, &receipt);

    let evidence_cassie = Arc::clone(&fixture.cassie);
    let case = case
        .metadata("setup_time_ns", setup_time_ns)
        .metadata("mixed_admission_receipt", RECEIPT_FILE)
        .runtime_evidence(move || evidence_cassie.metrics());
    let logical_operations =
        u64::try_from(CLIENTS * REQUESTS_PER_CLIENT).expect("mixed batch size");
    runner.measure_batch(case, logical_operations, || {
        runtime.block_on(run_arm(&clients));
        1_u64
    });
    if observed::manual_full() {
        runtime.block_on(observed::run(&fixture.cassie, &clients));
    }
    runtime.block_on(async {
        for (client, connection) in clients {
            drop(client);
            connection.await.expect("mixed admission pgwire connection");
        }
        listener.shutdown().await.expect("mixed admission listener");
    });
}

type Connection = (Arc<Client>, JoinHandle<()>);

async fn connect_clients(
    fixture: &workloads::BenchContext,
    config: &CassieRuntimeConfig,
) -> (PgwireListener, Vec<Connection>) {
    let socket = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mixed admission bind");
    let (listener, client, connection) =
        PgwireListener::start(socket, Arc::clone(&fixture.cassie), config)
            .await
            .expect("mixed admission listener start");
    let client_config = PgwireClientConfig::new(listener.port(), config);
    let mut clients = Vec::with_capacity(CLIENTS);
    clients.push((Arc::new(client), connection));
    for _ in 1..CLIENTS {
        let (client, connection) = client_config
            .connect()
            .await
            .expect("mixed admission connect");
        clients.push((Arc::new(client), connection));
    }
    for (index, (client, _)) in clients.iter().enumerate() {
        checked_query(client, query_for_client(index)).await;
    }
    (listener, clients)
}

fn query_for_client(index: usize) -> Query {
    if index < POINT_CLIENTS {
        POINT
    } else {
        SCAN_AGGREGATE
    }
}

fn explain(fixture: &workloads::BenchContext, query: Query) -> String {
    let plan = fixture
        .cassie
        .execute_sql(&fixture.session, &format!("EXPLAIN {}", query.sql), vec![])
        .expect("mixed admission EXPLAIN");
    let Some(Value::String(text)) = plan.rows().first().and_then(|row| row.first()) else {
        panic!("mixed admission EXPLAIN did not return a textual plan");
    };
    text.clone()
}

#[derive(Serialize)]
struct ClientSamples {
    client: usize,
    query: &'static str,
    latency_ns: Vec<u128>,
}

async fn run_arm(clients: &[Connection]) -> Vec<ClientSamples> {
    let barrier = Arc::new(Barrier::new(clients.len()));
    let mut tasks = JoinSet::new();
    for (index, (client, _)) in clients.iter().enumerate() {
        let client = Arc::clone(client);
        let barrier = Arc::clone(&barrier);
        let query = query_for_client(index);
        tasks.spawn(async move {
            let mut latency_ns = Vec::with_capacity(REQUESTS_PER_CLIENT);
            barrier.wait().await;
            for _ in 0..REQUESTS_PER_CLIENT {
                latency_ns.push(checked_query(&client, query).await);
            }
            ClientSamples {
                client: index,
                query: query.name,
                latency_ns,
            }
        });
    }
    let mut samples = Vec::with_capacity(clients.len());
    while let Some(result) = tasks.join_next().await {
        samples.push(result.expect("mixed admission client task"));
    }
    samples.sort_unstable_by_key(|sample| sample.client);
    samples
}

async fn capture_arms(cassie: &Cassie, clients: &[Connection]) -> Vec<serde_json::Value> {
    let mut arms = Vec::with_capacity(CALIBRATION_ARMS);
    for index in 0..CALIBRATION_ARMS {
        let before = boundary(cassie);
        let start = Instant::now();
        let client_samples = run_arm(clients).await;
        let elapsed_ns = start.elapsed().as_nanos();
        let after = boundary(cassie);
        arms.push(json!({
            "arm": index + 1,
            "elapsed_ns": elapsed_ns,
            "clients": client_samples,
            "boundary_before": before,
            "boundary_after": after,
        }));
    }
    arms
}

fn boundary(cassie: &Cassie) -> serde_json::Value {
    let mut metrics = cassie.metrics();
    json!({
        "feedback": metrics["feedback"].take(),
        "pgwire": metrics["pgwire"].take(),
        "query": metrics["query"].take(),
        "runtime": metrics["runtime"].take(),
    })
}

fn write_receipt(filename: &str, receipt: &serde_json::Value) {
    let directory = std::env::var_os("STRESS_OUTPUT_DIR")
        .map_or_else(|| PathBuf::from("target/stress"), PathBuf::from);
    std::fs::create_dir_all(&directory).expect("create mixed admission receipt directory");
    let bytes = serde_json::to_vec_pretty(receipt).expect("encode mixed admission receipt");
    std::fs::write(directory.join(filename), bytes).expect("write mixed admission receipt");
}

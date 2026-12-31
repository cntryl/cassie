//! Nullable primitive transport and aggregate paths with a hosted Sales counter comparison.
use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "tier3_application_queries/fixture.rs"]
pub mod application_fixture;
#[path = "tier3_application_queries/committed_fixture.rs"]
mod committed_fixture;
#[path = "tier3_system_typed_primitive/evidence.rs"]
mod evidence;
#[cfg(feature = "replay-benchmark-observation")]
#[path = "tier3_system_typed_primitive/finished_input_gate.rs"]
mod finished_input_gate;
#[cfg(feature = "replay-benchmark-observation")]
#[path = "tier3_system_typed_primitive/finished_input_pair.rs"]
mod finished_input_pair;
#[path = "tier3_system_typed_primitive/fixture.rs"]
mod fixture;
#[path = "support/fixture_dir.rs"]
mod fixture_dir;
#[path = "support/performance_benchmarks.rs"]
pub mod performance_benchmarks;
#[path = "tier3_system_typed_primitive/rowstore_transport_pair.rs"]
mod rowstore_transport_pair;
#[path = "tier3_system_typed_primitive/sales_counter_dispatch.rs"]
mod sales_counter_dispatch;
#[path = "tier3_system_typed_primitive/sales_counter_pair.rs"]
mod sales_counter_pair;
#[path = "support/stress.rs"]
pub mod stress;

const BENCHMARK: &str = "tier3_system_typed_primitive";

fn declaration(case: fixture::Case) -> stress::StressCase {
    stress::StressCase::new(case.name, "100k")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Representative,
                fixture::ROWS,
                fixture::FIXTURE,
            ),
            stress::OperationUnit::Query,
        )
        .metadata("storage_mode", "memory")
        .metadata("authority", case.authority)
        .metadata("covering_column_index", case.derived_index.to_string())
        .metadata(
            "query_memory_budget_bytes",
            fixture::QUERY_BYTES.to_string(),
        )
        .metadata(
            "native_memory_budget_bytes",
            fixture::NATIVE_BYTES.to_string(),
        )
        .metadata(
            "native_memtable_size_bytes",
            fixture::MEMTABLE_BYTES.to_string(),
        )
        .metadata("worker_count", "1")
        .metadata("result_cache", "disabled")
        .metadata("timed_private_trace_collection", "disabled")
}
fn benchmark() {
    let mut runner = stress::runner(performance_benchmarks::BenchmarkTier::Tier3, BENCHMARK);
    let selected = fixture::CASES
        .into_iter()
        .filter_map(|case| {
            let declaration = declaration(case);
            runner
                .is_enabled(&declaration)
                .then_some((case, declaration))
        })
        .collect::<Vec<_>>();
    if selected.is_empty() {
        runner.finish();
        return;
    }
    let started = Instant::now();
    let db = fixture::Db::seed();
    let setup_time = started.elapsed().as_nanos().to_string();
    let mut receipts = Vec::new();
    for (case, declaration) in selected {
        let sql = case.sql();
        let expected = case.expected();
        let oids = case.expected_column_oids();
        let (access, fallback, explain) = evidence::preflight(&db, case);
        let receipt = evidence::observe(&db, case, &explain);
        receipts.push(receipt);
        evidence::write("benchmark", &receipts);
        evidence::assert_valid(case, receipts.last().expect("diagnostic receipt"));
        let native = db.cassie.midge.native_memory_configuration();
        let declaration = declaration
            .metadata("setup_time_ns", &setup_time)
            .metadata("result_cardinality", "1")
            .metadata("resolved_native_total_bytes", native.total.to_string())
            .metadata(
                "resolved_native_memtable_limit_bytes",
                native.memtable_limit.to_string(),
            )
            .metadata(
                "resolved_native_flush_threshold_bytes",
                native.flush_threshold.to_string(),
            )
            .metadata(
                "resolved_native_transaction_pool_bytes",
                native.transaction_pool.to_string(),
            )
            .preflight_evidence(access, fallback)
            .runtime_evidence({
                let evidence_cassie = Arc::clone(&db.cassie);
                move || evidence_cassie.metrics()
            });
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            runner.measure_batch(declaration, 1, || {
                db.checked(&sql, &expected, oids);
                std::hint::black_box(1_usize)
            });
        });
    }
    runner.finish();
}
fn cpu_profile() {
    let requested = std::env::var("BENCH_TYPED_PRIMITIVE_CASE")
        .expect("CPU profile requires an exact workload");
    let case = fixture::CASES
        .into_iter()
        .find(|case| case.name == requested)
        .expect("one of the declared workloads");
    let seconds = std::env::var("BENCH_TYPED_PRIMITIVE_PROFILE_SECONDS")
        .map_or(Ok(30), |value| value.parse::<u64>())
        .expect("positive profile duration");
    assert!(
        (1..=600).contains(&seconds),
        "profile duration must be 1..=600 seconds"
    );
    let db = fixture::Db::seed();
    let sql = case.sql();
    let expected = case.expected();
    let oids = case.expected_column_oids();
    let (_, _, explain) = evidence::preflight(&db, case);
    let diagnostic = evidence::observe(&db, case, &explain);
    evidence::write("cpu-profile", std::slice::from_ref(&diagnostic));
    evidence::assert_valid(case, &diagnostic);
    let ready = serde_json::json!({"pid":std::process::id(),"executable":std::env::current_exe().expect("benchmark executable"),"workload":case.name,"seconds":seconds,"fixture":fixture::FIXTURE,"timed_private_trace_collection":false,"canonical_timing":false,"phase":"setup_complete_query_window_next"});
    println!("typed_primitive_cpu_ready={ready}");
    std::io::stdout().flush().expect("profile ready marker");
    let started = Instant::now();
    let mut queries = 0_u64;
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        while started.elapsed() < Duration::from_secs(seconds) {
            db.checked(&sql, &expected, oids);
            queries += 1;
        }
    });
    let complete = serde_json::json!({"phase":"query_window_complete","workload":case.name,"pid":std::process::id(),"queries":queries,"actual_window_ns":started.elapsed().as_nanos().to_string(),"canonical_timing":false,"allocation_counts":"unavailable_without_external_profiler"});
    println!("typed_primitive_cpu_complete={complete}");
    evidence::write("cpu-profile", &[diagnostic, ready, complete]);
}
fn rowstore_transport_selected() -> bool {
    if !cfg!(all(target_os = "linux", target_arch = "aarch64"))
        || std::env::var("BENCH_OWNER").as_deref() != Ok(BENCHMARK)
    {
        return false;
    }
    let event_name = std::env::var("GITHUB_EVENT_NAME").unwrap_or_default();
    let workflow = std::env::var("GITHUB_WORKFLOW").unwrap_or_default();
    let profile = std::env::var("BENCH_PROFILE").unwrap_or_default();
    sales_counter_dispatch::selects(&event_name, &workflow, &profile, Some(BENCHMARK), || {
        let path = std::env::var_os("GITHUB_EVENT_PATH").expect("workflow dispatch event path");
        std::fs::read(path).expect("read workflow dispatch event")
    })
    .expect("parse workflow dispatch inputs")
}

const FINISHED_INPUT_CHILD: &str = "CASSIE_BENCH_FINISHED_INPUT_CHILD";

#[cfg(not(feature = "replay-benchmark-observation"))]
fn run_finished_input_child() {
    assert!(
        std::env::var_os(FINISHED_INPUT_CHILD).is_none(),
        "finished-input child must have replay-benchmark-observation enabled"
    );
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = manifest.join("../../target/finished-input-bench-child");
    let status = std::process::Command::new(env!("CARGO"))
        .current_dir(manifest)
        .args([
            "bench",
            "--locked",
            "-p",
            "cassie-e2e",
            "--features",
            "replay-benchmark-observation",
            "--bench",
            BENCHMARK,
        ])
        .env("CARGO_TARGET_DIR", target)
        .env(FINISHED_INPUT_CHILD, "1")
        .status()
        .expect("run the isolated finished-input benchmark");
    assert!(status.success(), "finished-input child failed: {status}");
}

fn main() {
    #[cfg(feature = "replay-benchmark-observation")]
    if finished_input_gate::is_selected_child(
        std::env::var(FINISHED_INPUT_CHILD).ok().as_deref(),
        rowstore_transport_selected,
    ) {
        finished_input_pair::run();
        return;
    }
    evidence::validate_failure_classification();
    match std::env::var("BENCH_TYPED_PRIMITIVE_MODE")
        .unwrap_or_else(|_| "benchmark".into())
        .as_str()
    {
        "benchmark" => {
            benchmark();
            sales_counter_pair::run_selected();
            if rowstore_transport_selected() {
                rowstore_transport_pair::run();
                #[cfg(not(feature = "replay-benchmark-observation"))]
                run_finished_input_child();
            }
        }
        "cpu-profile" => cpu_profile(),
        other => panic!("unsupported primitive measurement mode: {other}"),
    }
}

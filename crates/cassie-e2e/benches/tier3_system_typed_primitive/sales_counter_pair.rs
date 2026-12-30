//! #1869 counter-cost diagnostic, separate from the registered benchmark samples.

use std::path::{Path, PathBuf};
use std::time::Instant;

use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use serde::Serialize;
use serde_json::{json, Value};
use tracing::subscriber::{with_default, NoSubscriber};

use super::application_fixture::{Database, Query};
use super::{committed_fixture, sales_counter_dispatch};

const QUERY_BUDGET: usize = 256 * 1024 * 1024;
const WARMUP_PAIRS: usize = 5;
const MEASURED_PAIRS: usize = 100;
const EXPECTED: [i64; 2] = [53_543_635, 2_994];

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Arm {
    CountersOff,
    CountersOn,
}

#[derive(Serialize)]
struct Pair {
    order: [Arm; 2],
    counters_off_ns: i64,
    counters_on_ns: i64,
    on_minus_off_ns: i64,
}

pub(super) fn run_selected() {
    if !cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        return;
    }
    let event_name = std::env::var("GITHUB_EVENT_NAME").unwrap_or_default();
    let workflow = std::env::var("GITHUB_WORKFLOW").unwrap_or_default();
    let profile = std::env::var("BENCH_PROFILE").unwrap_or_default();
    let selected = sales_counter_dispatch::selects(&event_name, &workflow, &profile, None, || {
        let path = std::env::var_os("GITHUB_EVENT_PATH").expect("workflow dispatch event path");
        std::fs::read(path).expect("read workflow dispatch event")
    })
    .expect("parse workflow dispatch inputs");
    if selected {
        let output = std::env::var_os("STRESS_OUTPUT_DIR").expect("hosted benchmark artifact path");
        run(&PathBuf::from(output));
    }
}

fn run(directory: &Path) {
    let workloads = committed_fixture::workloads(Some("sales/quarter_fact_scan"));
    let [workload] = workloads.as_slice() else {
        panic!("expected one Sales workload");
    };
    let [query] = workload.queries.as_slice() else {
        panic!("expected one quarter-fact scan");
    };
    assert_eq!(workload.name, "sales");
    assert_eq!(query.name, "quarter_fact_scan");
    let expected_text = EXPECTED.map(|cell| Some(cell.to_string()));
    query
        .verify_text(&[expected_text.to_vec()])
        .expect("Sales independent result");

    let db = Database::seed(workload, "memory", QUERY_BUDGET);
    let native = db.cassie.midge.native_memory_configuration();
    assert_eq!(native.mode, "memory");
    let (pairs, execution, plan) = with_default(NoSubscriber::default(), || {
        let pairs = measure(&db, query);
        let execution = untimed_execution(&db, query);
        let plan = db.explain(&query.sql);
        (pairs, execution, plan)
    });
    let summary = summarize(&pairs);
    let receipt = json!({
        "issue": 1869,
        "source_sha": std::env::var("GITHUB_SHA").expect("hosted source revision"),
        "run_id": std::env::var("CASSIE_BENCH_RUN_ID").expect("hosted benchmark run ID"),
        "host": {
            "os": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "available_parallelism": std::thread::available_parallelism().ok(),
            "runner_image": std::env::var("ImageOS").ok(),
            "runner_image_version": std::env::var("ImageVersion").ok(),
        },
        "fixture": {
            "sha256": committed_fixture::FIXTURE_SHA256,
            "workload": workload.name,
            "query": query.name,
            "sql": query.sql,
            "expected_rows": [EXPECTED],
            "seed": 42,
            "scale": 1,
            "schema": db.schema(),
            "storage": native,
        },
        "query_memory_budget_bytes": db.config().limits.query_memory_budget_bytes,
        "shared_query_memory_budget_bytes": db.cassie.runtime().snapshot().query.shared_memory_budget_bytes,
        "result_cache": "disabled",
        "execution_mode": "simple_query",
        "timed_scope": "counter enablement when selected and the same execute_sql_with_controls call",
        "warmup_pairs": WARMUP_PAIRS,
        "measured_pairs": MEASURED_PAIRS,
        "verified_requests": MEASURED_PAIRS * 2,
        "private_trace_collection": false,
        "summary": summary,
        "pairs": pairs,
        "untimed_execution": execution,
        "planned": { "source": "plain EXPLAIN", "plan": plan },
    });
    let filename = directory.join("tier3-sales-source-counter-pair.json");
    std::fs::create_dir_all(directory).expect("create benchmark artifact directory");
    std::fs::write(
        &filename,
        serde_json::to_vec_pretty(&receipt).expect("serialize Sales counter receipt"),
    )
    .expect("write Sales counter receipt");
    println!("Sales source counter pair: {}", filename.display());
}

fn checked_request(db: &Database, query: &Query, arm: Arm) -> (i64, QueryExecutionControls) {
    let controls = db.cassie.runtime().query_controls(Instant::now());
    let started = Instant::now();
    if arm == Arm::CountersOn {
        controls.statement_work().observe_source_reads();
    }
    let result = db.cassie.execute_sql_with_controls(
        db.session(),
        &query.sql,
        vec![],
        ExecutionMode::SimpleQuery,
        &controls,
    );
    let elapsed_ns = i64::try_from(started.elapsed().as_nanos()).expect("query duration fits i64");
    let result = result.expect("checked quarter-fact scan");
    query
        .verify(&result)
        .expect("exact quarter-fact scan result");
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    (elapsed_ns, controls)
}

fn measure(db: &Database, query: &Query) -> Vec<Pair> {
    (0..WARMUP_PAIRS + MEASURED_PAIRS)
        .filter_map(|index| {
            let mut order = [Arm::CountersOff, Arm::CountersOn];
            if !index.is_multiple_of(2) {
                order.reverse();
            }
            let [first, second] = order.map(|arm| checked_request(db, query, arm).0);
            let (counters_off_ns, counters_on_ns) = if order[0] == Arm::CountersOff {
                (first, second)
            } else {
                (second, first)
            };
            (index >= WARMUP_PAIRS).then_some(Pair {
                order,
                counters_off_ns,
                counters_on_ns,
                on_minus_off_ns: counters_on_ns - counters_off_ns,
            })
        })
        .collect()
}

fn summarize(pairs: &[Pair]) -> Value {
    let mut off: Vec<_> = pairs.iter().map(|pair| pair.counters_off_ns).collect();
    let mut on: Vec<_> = pairs.iter().map(|pair| pair.counters_on_ns).collect();
    let mut difference: Vec<_> = pairs.iter().map(|pair| pair.on_minus_off_ns).collect();
    json!({
        "quantiles": "nearest rank",
        "counters_off": quantiles(&mut off),
        "counters_on": quantiles(&mut on),
        "paired_on_minus_off": quantiles(&mut difference),
    })
}

fn quantiles(samples: &mut [i64]) -> Value {
    samples.sort_unstable();
    let rank = |percentile: usize| samples[(samples.len() * percentile).div_ceil(100) - 1];
    json!({"p05_ns": rank(5), "p50_ns": rank(50), "p95_ns": rank(95)})
}

fn untimed_execution(db: &Database, query: &Query) -> Value {
    // Storage deltas are for the isolated adapter, not statement-local counts.
    let [off, on] = [Arm::CountersOff, Arm::CountersOn].map(|arm| {
        let midge = &db.cassie.midge;
        let before = db.cassie.runtime().snapshot();
        let entries = midge.query_scan_entries_for_diagnostics();
        let opens = midge.query_scans_opened_for_diagnostics();
        let (_, controls) = checked_request(db, query, arm);
        let after = db.cassie.runtime().snapshot();
        let work = controls.statement_work();
        assert_eq!(work.observes_source_reads(), arm == Arm::CountersOn);
        let reads = work.read_counts();
        assert_eq!(
            after.execution_result_cache.hits,
            before.execution_result_cache.hits
        );
        json!({
            "statement_source_read": reads.source(),
            "statement_typed_work": reads.typed_work(),
            "statement_typed_fallback": reads.typed_decline_reason(),
            "statement_typed_aggregate": reads.typed_aggregate,
            "statement_general_data_reads": work.counts().data_reads,
            "adapter_scan_entries": midge.query_scan_entries_for_diagnostics() - entries,
            "adapter_scan_opens": midge.query_scans_opened_for_diagnostics() - opens,
        })
    });
    assert!(off["statement_source_read"].is_null());
    assert!(off["statement_typed_work"].is_null());
    assert_eq!(off["adapter_scan_opens"], on["adapter_scan_opens"]);
    assert_eq!(off["adapter_scan_entries"], on["adapter_scan_entries"]);
    json!({"counters_off": off, "counters_on": on})
}

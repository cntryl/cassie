//! #2098 baseline of request tracker operations on an ordinary RowStore read.

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::num::NonZeroUsize;
use std::path::PathBuf;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_core::request::memory_observation;
use cassie_runtime::controls::QueryCancellationHandle;
use serde::Deserialize;
use serde_json::{json, Value as Json};

const OWNER: &str = "tier3_system_query";
const ROWS: i64 = 257;
const QUERY_BUDGET: usize = 8 * 1024 * 1024;
const SHARED_BUDGET: usize = 16 * 1024 * 1024;
const SQL: &str = "SELECT id, body FROM request_charge_rows";

#[derive(Deserialize)]
struct Event {
    inputs: Inputs,
}

#[derive(Deserialize)]
struct Inputs {
    tier: String,
    profile: String,
    owner: Option<String>,
}

pub(super) fn run_if_selected() {
    if !cfg!(all(target_os = "linux", target_arch = "aarch64"))
        || std::env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch")
        || std::env::var("GITHUB_WORKFLOW").as_deref() != Ok("Bench Tiers 1–3")
        || std::env::var("BENCH_PROFILE").as_deref() != Ok("full")
    {
        return;
    }
    let path = std::env::var_os("GITHUB_EVENT_PATH").expect("dispatch event path");
    let bytes = std::fs::read(path).expect("read dispatch event");
    let Event { inputs } = serde_json::from_slice(&bytes).expect("manual dispatch inputs");
    if inputs.tier == "tier3" && inputs.profile == "full" && inputs.owner.as_deref() == Some(OWNER)
    {
        run();
    }
}

fn run() {
    let directory =
        PathBuf::from(std::env::var_os("STRESS_OUTPUT_DIR").expect("artifact directory"));
    std::fs::create_dir_all(&directory).expect("create artifact directory");
    let mut file = BufWriter::new(
        File::create(directory.join("tier3-request-memory-baseline.jsonl"))
            .expect("open request memory receipt"),
    );
    emit(
        &mut file,
        &json!({
            "issue": 2098,
            "source_sha": std::env::var("GITHUB_SHA").expect("hosted source revision"),
            "run": std::env::var("CASSIE_BENCH_RUN_ID").expect("hosted benchmark run"),
            "runner_image": std::env::var("ImageOS").ok(),
            "runner_image_version": std::env::var("ImageVersion").ok(),
            "owner": OWNER, "query": SQL, "fixture": "257 dense heap rows with one JSONB field",
            "storage_mode": "memory", "result_cache": "disabled", "execution_workers": 1,
            "scope": "one warm embedded request on its caller thread through result drop",
            "unit": "executed Rust request-memory tracker atomic operation, including failed CAS attempts",
            "counter_observation": "untimed", "cpu_profile": "not captured",
        }),
    );
    for shared in [None, NonZeroUsize::new(SHARED_BUDGET)] {
        let receipt = observe(shared);
        emit(&mut file, &receipt);
        assert_eq!(receipt["scan_entries"], ROWS, "matched heap scan");
        assert_eq!(receipt["local_bytes_after_drop"], 0);
        assert_eq!(receipt["shared_bytes_after_drop"], 0);
        assert_eq!(receipt["result_cache_hits"], 0);
        assert!(receipt["atomic_operations"]
            .as_u64()
            .is_some_and(|count| count > 0));
    }
}

fn emit(file: &mut BufWriter<File>, receipt: &Json) {
    serde_json::to_writer(&mut *file, receipt).expect("write request memory receipt");
    writeln!(file).expect("write receipt newline");
    file.flush().expect("retain request memory receipt");
}

fn seed(shared: Option<NonZeroUsize>) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = QUERY_BUDGET;
    config.limits.shared_query_memory_budget_bytes = shared;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_scan_workers = 1;
    config.limits.parallel_aggregation_workers = 1;
    config.limits.max_query_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("start memory fixture");
    cassie.midge.configure_lane_cache_budget(0);
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE request_charge_rows (id INTEGER PRIMARY KEY, body JSONB NOT NULL)",
            vec![],
        )
        .expect("create ordinary heap");
    let tuples = (1..=ROWS)
        .map(|id| format!("({id},'{{\"row\":{id}}}'::jsonb)"))
        .collect::<Vec<_>>()
        .join(",");
    cassie
        .execute_sql(
            &session,
            &format!("INSERT INTO request_charge_rows VALUES {tuples}"),
            vec![],
        )
        .expect("seed committed heap rows");
    (cassie, session)
}

fn observe(shared: Option<NonZeroUsize>) -> Json {
    let (cassie, session) = seed(shared);
    let expected = (1..=ROWS)
        .map(|id| vec![Value::Int64(id), Value::Json(json!({"row": id}))])
        .collect::<Vec<_>>();
    for _ in 0..4 {
        let result = cassie
            .execute_sql(&session, SQL, vec![])
            .expect("warm heap read");
        verify(result.rows(), &expected);
    }
    let before = cassie.midge.query_scan_entries_for_diagnostics();
    let (memory, counts) = memory_observation::measure(|| {
        let (result, memory) = cassie
            .execute_sql_with_cancellation_converted(
                &session,
                SQL,
                vec![],
                &QueryCancellationHandle::new(),
                |result, controls| Ok((result, controls.request_memory().clone())),
            )
            .expect("measure heap read");
        verify(result.rows(), &expected);
        drop(result);
        memory
    });
    let scan_entries = cassie.midge.query_scan_entries_for_diagnostics() - before;
    let snapshot = cassie.runtime().snapshot();
    let plan = cassie
        .explain_sql_with_cancellation_converted(
            &session,
            &format!("EXPLAIN {SQL}"),
            vec![],
            &QueryCancellationHandle::new(),
            |output, _| Ok(output.into_parts().1),
        )
        .expect("heap plan after measurement");
    assert_eq!(
        snapshot.query.shared_memory_budget_bytes,
        shared.map(|bytes| u64::try_from(bytes.get()).expect("shared limit"))
    );
    let receipt = json!({
        "query_budget_bytes": QUERY_BUDGET, "shared_budget_bytes": shared,
        "expected_rows": ROWS, "verified_rows": expected.len(), "scan_entries": scan_entries,
        "scan_unit": "instrumented Midge-instance visited entry",
        "atomic_operations": counts.total(), "counts": counts,
        "per_input_row": {"numerator": counts.total(), "denominator": scan_entries},
        "local_bytes_after_drop": memory.current_bytes(), "local_peak_bytes": memory.peak_bytes(),
        "shared_bytes_after_drop": snapshot.query.shared_current_accounted_memory_bytes,
        "result_cache_hits": snapshot.execution_result_cache.hits,
        "plan": plan,
    });
    drop(plan);
    cassie.shutdown();
    receipt
}

fn verify(actual: &[Vec<Value>], expected: &[Vec<Value>]) {
    assert_eq!(actual.len(), expected.len());
    let mut sorted = actual.iter().collect::<Vec<_>>();
    sorted.sort_unstable_by_key(|row| row.first().and_then(Value::as_i64));
    assert!(sorted.into_iter().eq(expected), "exact heap rows");
}

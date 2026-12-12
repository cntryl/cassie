//! Filtered embedded diagnostic for the matched PostgreSQL application fixtures.

use std::process::Command;
use std::time::Instant;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[path = "tier3_application_queries/fixture.rs"]
mod fixture;
#[path = "support/fixture_dir.rs"]
mod fixture_dir;
#[path = "tier3_application_queries/work.rs"]
mod work;

use fixture::{Database, Query, Workload};

// SHA-256 of the complete canonical snapshot used by the paired comparison:
// json.dumps([asdict(w) for w in (sales, rbac, accounting)], sort_keys=True).
const FIXTURE_SHA256: &str = "221aea0a81c193adeea522f9de855bc86fbc3c32e8741ce99d69002a0e9cafa2";

struct Settings {
    storage_mode: String,
    budget_bytes: usize,
    warmups: usize,
    samples: usize,
    filter: Option<String>,
}

impl Settings {
    fn from_env() -> Self {
        let storage_mode = setting("CASSIE_STORAGE_MODE").unwrap_or_else(|| "memory".into());
        assert!(
            matches!(storage_mode.as_str(), "memory" | "local"),
            "CASSIE_STORAGE_MODE must be memory or local"
        );
        let samples = number("BENCH_APPLICATION_SAMPLES", 20);
        assert!(
            (1..=100_000).contains(&samples),
            "sample count must be in 1..=100000"
        );
        Self {
            storage_mode,
            budget_bytes: number("BENCH_APPLICATION_QUERY_MIB", 256)
                .checked_mul(1024 * 1024)
                .filter(|budget| *budget > 0)
                .expect("positive query budget in MiB"),
            warmups: number("BENCH_APPLICATION_WARMUPS", 3),
            samples,
            filter: setting("BENCH_APPLICATION_FILTER"),
        }
    }
}

fn setting(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| {
        value
            .into_string()
            .unwrap_or_else(|_| panic!("invalid {name}"))
    })
}

fn number(name: &str, default: usize) -> usize {
    setting(name).map_or(default, |value| {
        value.parse().unwrap_or_else(|_| panic!("invalid {name}"))
    })
}

fn workloads(filter: Option<&str>) -> Vec<Workload> {
    let output = Command::new("python3")
        .args(["-B", "-E", "-S", "-m", "tier3_application_queries"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/benches"))
        .output()
        .expect("python3 is required to build the application fixtures");
    assert!(
        output.status.success(),
        "application fixture generation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(&output.stdout)),
        FIXTURE_SHA256,
        "application fixture differs from the seed 42 comparison"
    );
    let data = serde_json::from_slice(&output.stdout).expect("decode application fixtures");
    fixture::select(data, filter).expect("select application queries")
}

fn main() {
    let settings = Settings::from_env();
    let started = Instant::now();
    let selected = workloads(settings.filter.as_deref());
    println!(
        "{}",
        json!({
            "event": "profile",
            "client": "embedded",
            "storage": settings.storage_mode,
            "storage_read_unit": "runtime_storage_read",
            "seed": 42,
            "scale": 1,
            "fixture_sha256": FIXTURE_SHA256,
            "fixture_ns": started.elapsed().as_nanos(),
            "filter": settings.filter,
            "selected_queries": selected.iter().map(|w| w.queries.len()).sum::<usize>(),
            "samples": settings.samples,
            "warmups": settings.warmups,
            "query_budget_bytes": settings.budget_bytes,
            "result_cache": "disabled",
        })
    );
    for workload in &selected {
        benchmark(workload, &settings);
    }
}

fn benchmark(workload: &Workload, settings: &Settings) {
    let started = Instant::now();
    let db = Database::seed(workload, &settings.storage_mode, settings.budget_bytes);
    println!(
        "{}",
        json!({
            "event": "setup",
            "workload": workload.name,
            "layout": "relational",
            "setup_ns": started.elapsed().as_nanos(),
        })
    );
    for query in &workload.queries {
        measure(&db, &workload.name, query, settings);
    }
}

fn checked_request(db: &Database, query: &Query) -> (u128, Value) {
    let before = db.cassie.runtime().snapshot();
    let started = Instant::now();
    let (result, memory) = std::hint::black_box(db.request(&query.sql));
    let elapsed = started.elapsed().as_nanos();
    let after = db.cassie.runtime().snapshot();
    query
        .verify(&result)
        .unwrap_or_else(|error| panic!("{error}"));
    let result_bytes = result.admission().bytes();
    drop(result);
    let observed = work::delta(&before, &after, &memory, result_bytes)
        .unwrap_or_else(|error| panic!("{}: {error}", query.name));
    (elapsed, observed)
}

fn measure(db: &Database, workload: &str, query: &Query, settings: &Settings) {
    let (first_ns, first_work) = checked_request(db, query);
    for _ in 0..settings.warmups {
        drop(checked_request(db, query));
    }
    let (samples, sample_work): (Vec<_>, Vec<_>) = (0..settings.samples)
        .map(|_| checked_request(db, query))
        .unzip();
    let mut sorted = samples.clone();
    sorted.sort_unstable();
    let p50 = u128::midpoint(sorted[(sorted.len() - 1) / 2], sorted[sorted.len() / 2]);
    let p95 = sorted[(sorted.len() * 95).div_ceil(100) - 1];
    println!(
        "{}",
        json!({
            "event": "query",
            "workload": workload,
            "layout": "relational",
            "query": query.name,
            "sql": query.sql,
            "result": "matched",
            "first_ns": first_ns,
            "first_work": first_work,
            "samples_ns": samples,
            "sample_work": sample_work,
            "repeat_work": sample_work.last().expect("positive sample count"),
            "p50_ns": p50,
            "p95_ns": p95,
        })
    );
}

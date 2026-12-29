//! Filtered diagnostic for the matched PostgreSQL application fixtures.
//!
//! `BENCH_APPLICATION_CLIENT=embedded` (the default) times `Cassie` calls in
//! process. `pgwire` also times each statement over a loopback pgwire
//! connection, interleaved with the embedded call on the same database, and
//! reports both; their difference is the protocol's fixed cost per statement.
//!
//! `BENCH_APPLICATION_PROFILE=<directory>` then profiles each query in a
//! separate loop and reports where its CPU time goes by stage and function.
//! `BENCH_APPLICATION_OBSERVE=1` runs a separate embedded work diagnostic.
//! With `replay-benchmark-observation`, `BENCH_APPLICATION_PARTIALS=1`
//! compares ordinary and diagnostic grouped reads in fresh embedded databases.

use std::time::Instant;

use serde_json::{json, Value};

/// The server binary's allocator, so in-process timings and profiles match it.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(unix)]
#[path = "tier3_application_queries/classify.rs"]
mod classify;
#[path = "tier3_application_queries/fixture.rs"]
mod fixture;
#[path = "support/fixture_dir.rs"]
mod fixture_dir;
#[path = "tier3_application_queries/observation.rs"]
mod observation;
#[cfg(feature = "replay-benchmark-observation")]
#[path = "tier3_application_queries/partial_groups.rs"]
mod partial_groups;
#[path = "support/pgwire_listener.rs"]
mod pgwire_listener;
#[cfg(unix)]
#[path = "tier3_application_queries/profile.rs"]
mod profile;
#[path = "tier3_application_queries/wire.rs"]
mod wire;
#[path = "tier3_application_queries/work.rs"]
mod work;

use fixture::{Database, Query, Workload};
use wire::Wire;

// Seed-42 snapshot shared with the PostgreSQL comparison, and its SHA-256.
// See `tools/parity/README.md` to regenerate it.
const FIXTURES: &[u8] = include_bytes!("tier3_application_queries/fixtures.json");
const FIXTURE_SHA256: &str = "449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228";

struct Settings {
    storage_mode: String,
    budget_bytes: usize,
    warmups: usize,
    samples: usize,
    filter: Option<String>,
    pgwire: bool,
    observe: bool,
    profile: Option<Profiling>,
}

/// The opt-in CPU profile: where to write it, how long to sample each query
/// and client, and how often.
struct Profiling {
    directory: std::path::PathBuf,
    minimum: std::time::Duration,
    hz: i32,
}

impl Settings {
    fn from_env() -> Self {
        let storage_mode = setting("CASSIE_STORAGE_MODE").unwrap_or_else(|| "memory".into());
        assert!(
            matches!(storage_mode.as_str(), "memory" | "local"),
            "CASSIE_STORAGE_MODE must be memory or local"
        );
        let client = setting("BENCH_APPLICATION_CLIENT").unwrap_or_else(|| "embedded".into());
        assert!(
            matches!(client.as_str(), "embedded" | "pgwire"),
            "BENCH_APPLICATION_CLIENT must be embedded or pgwire"
        );
        let pgwire = client == "pgwire";
        let profile = setting("BENCH_APPLICATION_PROFILE");
        let observe = observation::enabled(
            setting("BENCH_APPLICATION_OBSERVE").as_deref(),
            pgwire,
            profile.is_some(),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let samples = if observe {
            0
        } else {
            let samples = number("BENCH_APPLICATION_SAMPLES", 20);
            assert!(
                (1..=100_000).contains(&samples),
                "sample count must be in 1..=100000"
            );
            samples
        };
        Self {
            storage_mode,
            budget_bytes: number("BENCH_APPLICATION_QUERY_MIB", 256)
                .checked_mul(1024 * 1024)
                .filter(|budget| *budget > 0)
                .expect("positive query budget in MiB"),
            warmups: number("BENCH_APPLICATION_WARMUPS", 3),
            samples,
            filter: setting("BENCH_APPLICATION_FILTER"),
            pgwire,
            observe,
            profile: profile.map(|directory| {
                assert!(
                    !directory.is_empty(),
                    "BENCH_APPLICATION_PROFILE names a directory"
                );
                let hz = number("BENCH_APPLICATION_PROFILE_HZ", 997);
                assert!(
                    (1..=10_000).contains(&hz),
                    "profile frequency must be in 1..=10000"
                );
                Profiling {
                    // Cargo runs a benchmark from its package directory.
                    directory: std::path::absolute(&directory).expect("profile directory"),
                    minimum: std::time::Duration::from_millis(
                        u64::try_from(number("BENCH_APPLICATION_PROFILE_MS", 2_000))
                            .expect("profile duration in milliseconds"),
                    ),
                    hz: i32::try_from(hz).expect("profile frequency"),
                }
            }),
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
    assert_eq!(
        fixture::sha256(FIXTURES),
        FIXTURE_SHA256,
        "application fixture differs from the seed 42 comparison"
    );
    let data = serde_json::from_slice(FIXTURES).expect("decode application fixtures");
    fixture::select(data, filter).expect("select application queries")
}

fn main() {
    let settings = Settings::from_env();
    let started = Instant::now();
    let selected = workloads(settings.filter.as_deref());
    match setting("BENCH_APPLICATION_PARTIALS").as_deref() {
        None | Some("0") => {}
        #[cfg(feature = "replay-benchmark-observation")]
        Some("1") => return partial_groups::run(&selected, &settings),
        #[cfg(not(feature = "replay-benchmark-observation"))]
        Some("1") => panic!("BENCH_APPLICATION_PARTIALS requires replay-benchmark-observation"),
        Some(_) => panic!("BENCH_APPLICATION_PARTIALS must be 0 or 1"),
    }
    if settings.observe {
        observe(&selected, &settings);
        return;
    }
    println!(
        "{}",
        json!({
            "event": "profile",
            "client": client_name(settings.pgwire),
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
            "cpu_profile": settings.profile.as_ref().map(|profile| json!({
                "directory": profile.directory,
                "minimum_ms": profile.minimum.as_millis(),
                "hz": profile.hz,
            })),
        })
    );
    for workload in &selected {
        benchmark(workload, &settings);
    }
}

fn observe(workloads: &[Workload], settings: &Settings) {
    println!(
        "{}",
        json!({
            "event": "observation_profile",
            "client": "embedded",
            "storage": settings.storage_mode,
            "seed": 42,
            "scale": 1,
            "fixture_sha256": FIXTURE_SHA256,
            "filter": settings.filter,
            "selected_queries": workloads.iter().map(|w| w.queries.len()).sum::<usize>(),
            "warmups": settings.warmups,
            "observed_requests_per_query": 2,
            "query_budget_bytes": settings.budget_bytes,
            "result_cache": "disabled",
        })
    );
    for workload in workloads {
        let db = Database::seed(workload, &settings.storage_mode, settings.budget_bytes);
        for query in &workload.queries {
            println!(
                "{}",
                observation::receipt(&db, &workload.name, query, settings.warmups)
            );
        }
    }
}

/// Seeds one workload; with profiling on, the load is profiled as `<workload>.setup`.
fn seed(workload: &Workload, settings: &Settings) -> Database {
    let load = || Database::seed(workload, &settings.storage_mode, settings.budget_bytes);
    let Some(profiling) = &settings.profile else {
        return load();
    };
    let mut db = None;
    let capture = profile::capture(profiling.hz, std::time::Duration::ZERO, 1, || {
        db = Some(load());
    });
    capture.write(&profiling.directory, &format!("{}.setup", workload.name));
    db.expect("seeded workload")
}

fn benchmark(workload: &Workload, settings: &Settings) {
    let started = Instant::now();
    let db = seed(workload, settings);
    println!(
        "{}",
        json!({
            "event": "setup",
            "workload": workload.name,
            "layout": "relational",
            "setup_ns": started.elapsed().as_nanos(),
        })
    );
    let wire = settings.pgwire.then(|| Wire::start(&db));
    for query in &workload.queries {
        measure(&db, wire.as_ref(), &workload.name, query, settings);
    }
}

const fn client_name(pgwire: bool) -> &'static str {
    if pgwire {
        "pgwire"
    } else {
        "embedded"
    }
}

/// The median and 95th percentile of the samples, in nanoseconds.
fn percentiles(samples: &[u128]) -> (u128, u128) {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let p50 = u128::midpoint(sorted[(sorted.len() - 1) / 2], sorted[sorted.len() / 2]);
    let p95 = sorted[(sorted.len() * 95).div_ceil(100) - 1];
    (p50, p95)
}

fn checked_request(db: &Database, query: &Query) -> (u128, Value) {
    let (elapsed, work, _) = checked_request_with_memory(db, query);
    (elapsed, work)
}

fn checked_request_with_memory(
    db: &Database,
    query: &Query,
) -> (u128, Value, cassie_core::request::RequestMemory) {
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
    (elapsed, observed, memory)
}

fn measure(db: &Database, wire: Option<&Wire>, workload: &str, query: &Query, settings: &Settings) {
    let (first_ns, first_work) = checked_request(db, query);
    let first_wire_ns = wire.map(|wire| wire.request(query));
    for _ in 0..settings.warmups {
        drop(checked_request(db, query));
        if let Some(wire) = wire {
            wire.request(query);
        }
    }
    let mut samples = Vec::with_capacity(settings.samples);
    let mut sample_work = Vec::with_capacity(settings.samples);
    let mut wire_samples = Vec::with_capacity(settings.samples);
    for _ in 0..settings.samples {
        let (elapsed, work) = checked_request(db, query);
        samples.push(elapsed);
        sample_work.push(work);
        if let Some(wire) = wire {
            wire_samples.push(wire.request(query));
        }
    }
    let (p50, p95) = percentiles(&samples);
    let mut event = json!({
        "event": "query",
        "client": client_name(wire.is_some()),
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
    });
    if wire.is_some() {
        let (wire_p50, wire_p95) = percentiles(&wire_samples);
        // The embedded figures stay under their usual names; the pgwire
        // figures sit beside them, from samples interleaved one for one.
        event["pgwire"] = json!({
            "first_ns": first_wire_ns,
            "samples_ns": wire_samples,
            "p50_ns": wire_p50,
            "p95_ns": wire_p95,
            "overhead_p50_ns": wire_p50.saturating_sub(p50),
        });
    }
    println!("{event}");
    if let Some(profiling) = &settings.profile {
        cpu_profile(db, wire, workload, query, profiling);
    }
}

/// Profiles the embedded request, then the pgwire round trip, each in its own
/// loop after the timed samples, and reports both.
#[cfg(unix)]
fn cpu_profile(
    db: &Database,
    wire: Option<&Wire>,
    workload: &str,
    query: &Query,
    profiling: &Profiling,
) {
    const TOP: usize = 15;
    const MIN_REQUESTS: u64 = 20;
    let mut clients = vec![(
        "embedded",
        profile::capture(profiling.hz, profiling.minimum, MIN_REQUESTS, || {
            drop(std::hint::black_box(db.request(&query.sql)));
        }),
    )];
    if let Some(wire) = wire {
        clients.push((
            "pgwire",
            profile::capture(profiling.hz, profiling.minimum, MIN_REQUESTS, || {
                wire.round_trip(query);
            }),
        ));
    }
    for (client, capture) in clients {
        let stem = format!("{workload}.{}.{client}", query.name);
        capture.write(&profiling.directory, &stem);
        let mut event = json!({
            "event": "cpu_profile",
            "client": client,
            "workload": workload,
            "query": query.name,
            "files": profiling.directory.join(&stem),
        });
        event["profile"] = capture.event(TOP);
        println!("{event}");
    }
}

#[cfg(not(unix))]
fn cpu_profile(_: &Database, _: Option<&Wire>, _: &str, _: &Query, _: &Profiling) {
    panic!("BENCH_APPLICATION_PROFILE needs a Unix host");
}

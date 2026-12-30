//! #2072. Separate authenticated connection timings and whole-process CPU samples.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::runtime::PgwireSnapshot;
#[cfg(feature = "replay-benchmark-observation")]
use cassie::runtime::PgwireWorkerTotals;
use futures_util::future::join_all;
use serde_json::json;

use super::{client_config, close, connect, workloads, DEADLINE};

#[path = "login_samples.rs"]
mod login_samples;
use login_samples::{LoginSamples, Sample};

const WINDOW: Duration = Duration::from_secs(2);
const HZ: i32 = 99;

fn process_cpu_ns() -> u128 {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    u128::try_from(time.tv_sec).unwrap() * 1_000_000_000 + u128::try_from(time.tv_nsec).unwrap()
}

#[cfg(feature = "replay-benchmark-observation")]
fn auth_worker(cassie: &Cassie) -> PgwireWorkerTotals {
    cassie
        .runtime()
        .pgwire_worker_observations()
        .remove("pgwire_auth")
        .expect("completed password worker")
}

#[derive(serde::Serialize)]
struct Login {
    #[serde(rename = "connect_to_ready_ns")]
    connect_to_ready: u128,
    #[serde(rename = "select_ns")]
    select: u128,
    #[serde(rename = "close_ns")]
    close: u128,
}

async fn exchange(config: &tokio_postgres::Config) -> Login {
    let start = Instant::now();
    let connection = connect(config)
        .await
        .expect("fresh authenticated connection");
    let ready = Instant::now();
    let row = connection
        .client
        .query_one("SELECT 1", &[])
        .await
        .expect("extended query");
    assert_eq!(row.len(), 1);
    let value = match *row.columns()[0].type_() {
        tokio_postgres::types::Type::INT4 => i64::from(row.get::<_, i32>(0)),
        tokio_postgres::types::Type::INT8 => row.get::<_, i64>(0),
        ref data_type => panic!("unexpected SELECT 1 result type {data_type}"),
    };
    assert_eq!(value, 1);
    let selected = Instant::now();
    close(connection).await;
    Login {
        connect_to_ready: ready.duration_since(start).as_nanos(),
        select: selected.duration_since(ready).as_nanos(),
        close: selected.elapsed().as_nanos(),
    }
}

async fn client_window(config: &tokio_postgres::Config, deadline: Instant) -> Vec<Login> {
    let mut logins = Vec::new();
    while Instant::now() < deadline {
        logins.push(exchange(config).await);
    }
    assert!(!logins.is_empty(), "every client must make progress");
    logins
}

fn sample_cpu(report: &pprof::Report) -> LoginSamples {
    let mut counts = LoginSamples::default();
    for (frames, count) in &report.data {
        let symbols = frames
            .frames
            .iter()
            .flatten()
            .map(pprof::Symbol::name)
            .collect::<Vec<_>>();
        let sample = Sample::classify(symbols.iter().map(String::as_str));
        counts.record(sample, u64::try_from(*count).unwrap());
    }
    counts
}

#[cfg(feature = "replay-benchmark-observation")]
fn verify_workers(
    cassie: &Cassie,
    before: &PgwireWorkerTotals,
    completed: u64,
) -> serde_json::Value {
    let after = auth_worker(cassie);
    assert_eq!(after.workers - before.workers, completed);
    assert_eq!(after.workers_without_observation, 0);
    assert_eq!(after.native_failures, 0);
    assert_eq!(after.native_unknown_outcomes, 0);
    json!({
        "calls": completed,
        "dispatch_to_start_ns": after.dispatch_to_start_elapsed_ns - before.dispatch_to_start_elapsed_ns,
        "operation_ns": after.operation_elapsed_ns - before.operation_elapsed_ns,
        "cleanup_ns": after.cleanup_elapsed_ns - before.cleanup_elapsed_ns,
    })
}

fn verify_worker_boundary(
    before: &PgwireSnapshot,
    after: &PgwireSnapshot,
    completed: u64,
) -> serde_json::Value {
    let count = |totals: &std::collections::BTreeMap<String, u64>| {
        totals.get("pgwire_auth").copied().unwrap_or_default()
    };
    let started = count(&after.blocking_started_total) - count(&before.blocking_started_total);
    let finished = count(&after.blocking_completed_total) - count(&before.blocking_completed_total);
    assert_eq!(started, completed);
    assert_eq!(finished, completed);
    assert_eq!(
        count(&after.blocking_error_total),
        count(&before.blocking_error_total)
    );
    assert_eq!(
        count(&after.blocking_join_failed_total),
        count(&before.blocking_join_failed_total)
    );
    json!({
        "started": started,
        "completed": finished,
        "sum_of_worker_boundary_wall_ms": count(&after.blocking_elapsed_ms_total)
            .checked_sub(count(&before.blocking_elapsed_ms_total))
            .expect("worker boundary elapsed counter must not regress"),
    })
}

async fn measure(clients: usize, repeat: usize, profile: bool) {
    let config = CassieRuntimeConfig {
        password: uuid::Uuid::new_v4().to_string(),
        ..CassieRuntimeConfig::default()
    };
    let cassie =
        Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("memory server"));
    cassie.startup().expect("start server");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let client = client_config(listener.local_addr().unwrap(), &config);
    let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
    let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
        listener,
        Arc::clone(&cassie),
        config,
        Arc::clone(&shutdown),
    ));
    // Complete the initial connection and lazy initialization outside both windows.
    tokio::time::timeout(DEADLINE, exchange(&client))
        .await
        .expect("warm connection");
    #[cfg(feature = "replay-benchmark-observation")]
    let before = auth_worker(&cassie);
    let pgwire_before = cassie.runtime().snapshot().pgwire;
    let guard = profile.then(|| {
        pprof::ProfilerGuardBuilder::default()
            .frequency(HZ)
            .blocklist(&["libgcc", "vdso"])
            .build()
            .expect("start CPU sampler")
    });
    let cpu_start = process_cpu_ns();
    let started = Instant::now();
    let deadline = started + WINDOW;
    let logins = tokio::time::timeout(
        DEADLINE,
        join_all((0..clients).map(|_| client_window(&client, deadline))),
    )
    .await
    .expect("login window and client drain");
    let wall_ns = started.elapsed().as_nanos();
    let process_ns = process_cpu_ns() - cpu_start;
    let samples =
        guard.map(|guard| sample_cpu(&guard.report().build().expect("resolve CPU samples")));

    shutdown.request();
    tokio::time::timeout(DEADLINE, server)
        .await
        .expect("shutdown")
        .expect("server task")
        .expect("stop listener");
    let completed = logins.iter().map(Vec::len).sum::<usize>();
    let completed_u64 = u64::try_from(completed).unwrap();
    #[cfg(feature = "replay-benchmark-observation")]
    let workers = verify_workers(&cassie, &before, completed_u64);
    #[cfg(not(feature = "replay-benchmark-observation"))]
    let workers = serde_json::Value::Null;
    let pgwire = cassie.runtime().snapshot().pgwire;
    let worker_boundary = verify_worker_boundary(&pgwire_before, &pgwire, completed_u64);
    assert_eq!(
        pgwire.auth_ok_total - pgwire_before.auth_ok_total,
        completed_u64
    );
    assert_eq!(pgwire.auth_failed_total, 0);
    assert_eq!(
        pgwire.extended_queries_total - pgwire_before.extended_queries_total,
        completed_u64
    );
    assert_eq!(pgwire.active_sessions, 0);
    assert_eq!(pgwire.active_password_auth_workers, 0);
    assert_eq!(
        pgwire.sessions_started_total,
        pgwire.sessions_finished_total
    );
    cassie.shutdown();

    let result = json!({
        "event": "password_login",
        "repeat": repeat,
        "clients": clients,
        "completed": completed,
        "window_ns": WINDOW.as_nanos(),
        "wall_ns": wall_ns,
        "process_cpu_ns": process_ns,
        "pgwire_auth": workers,
        "pgwire_auth_boundary": worker_boundary,
        "exchanges": logins,
        "profiled": profile,
    });
    report_window(result, samples, completed, wall_ns);
}

fn report_window(
    mut result: serde_json::Value,
    samples: Option<LoginSamples>,
    completed: usize,
    wall_ns: u128,
) {
    if let Some(samples) = samples {
        result["samples"] = json!(samples);
        result["sample_total"] = json!(samples.total());
        result["sample_frequency_hz"] = json!(HZ);
        result["sampled_cpu_ns"] =
            json!(u128::from(samples.total()) * 1_000_000_000 / u128::try_from(HZ).unwrap());
        result["verification_share_ppm"] = json!(
            u128::from(samples.verification) * 1_000_000 / u128::from(samples.total().max(1))
        );
        println!("{result}");
        assert!(
            samples.verification > 0,
            "no resolved password verification samples"
        );
    } else {
        result["connections_per_second"] = json!(
            f64::from(u32::try_from(completed).unwrap())
                / Duration::from_nanos(u64::try_from(wall_ns).unwrap()).as_secs_f64()
        );
        println!("{result}");
    }
}

pub(super) fn run() {
    assert_eq!(
        std::env::var("CASSIE_STORAGE_MODE").as_deref(),
        Ok("memory")
    );
    println!(
        "{}",
        json!({
            "event": "password_login_profile",
            "os": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "available_parallelism": std::thread::available_parallelism().ok().map(usize::from),
            "cpu_max": std::fs::read_to_string("/sys/fs/cgroup/cpu.max").ok(),
            "memory_max": std::fs::read_to_string("/sys/fs/cgroup/memory.max").ok(),
            "storage": "memory",
            "protocol": "pgwire_extended",
            "cpu_scope": "client_and_server",
            "worker_observations_enabled": cfg!(feature = "replay-benchmark-observation"),
            "warmups": 1,
            "user_attempts_per_minute": CassieRuntimeConfig::default().auth_user_attempts_per_minute,
            "ip_attempts_per_minute": CassieRuntimeConfig::default().auth_ip_attempts_per_minute,
        })
    );
    let runtime = workloads::runtime();
    for clients in [1, 4] {
        for repeat in 1..=3 {
            runtime.block_on(measure(clients, repeat, false));
        }
        runtime.block_on(measure(clients, 1, true));
    }
}

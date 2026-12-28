//! #2070. Run the Tier 5 transport benchmark with the observation feature.
//! Retain stdout as JSON lines.
// CASSIE_STORAGE_MODE=local BENCH_WRITER_SCALING=1 cargo bench --locked -p cassie-e2e
//     --features replay-benchmark-observation --bench tier5_scaling_transport

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::runtime::{PgwireSnapshot, PgwireWorkerTotals};
use cassie::types::Value;
use cassie_test_support::support_sql::with_test_root_password;
use futures_util::future::join_all;
use serde_json::{json, Value as Json};
use tokio::net::TcpListener;
use tokio_postgres::{Client, SimpleQueryMessage};

use super::workloads::{
    self,
    pgwire_listener::{PgwireClientConfig, PgwireListener},
};

#[path = "../support/fixture_dir.rs"]
mod fixture_dir;

const ROWS: usize = 500;
const KEYS: usize = 10;
const WORKERS: usize = 4;
const WINDOW: Duration = Duration::from_secs(2);
const REPEATS: u32 = 3;

#[derive(Clone, Copy)]
enum Layout {
    Shared,
    Separate,
}

impl Layout {
    const fn name(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Separate => "separate",
        }
    }

    fn tables(self, clients: usize) -> Vec<String> {
        match self {
            Self::Shared => vec!["cp".to_owned()],
            Self::Separate => (0..clients).map(|i| format!("own{i}")).collect(),
        }
    }

    const fn target(self, client: usize) -> (usize, usize) {
        match self {
            Self::Shared => (0, client * KEYS),
            Self::Separate => (client, 0),
        }
    }
}

pub(super) fn run() {
    assert_eq!(std::env::var("CASSIE_STORAGE_MODE").as_deref(), Ok("local"));
    let mut config = with_test_root_password(CassieRuntimeConfig::default());
    config.limits.max_query_workers = WORKERS;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    println!(
        "{}",
        json!({
            "event": "writer_scaling_profile",
            "protocol": "pgwire_simple",
            "storage": "local",
            "data_directory_root": std::env::temp_dir(),
            "rows_per_table": ROWS,
            "keys_per_client": KEYS,
            "window_ms": WINDOW.as_millis(),
            "repeats": REPEATS,
            "query_workers": WORKERS,
            "query_memory_budget_bytes": config.limits.query_memory_budget_bytes,
            "storage_memory_budget_bytes": config.storage_memory_budget_bytes,
            "os": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "available_parallelism": std::thread::available_parallelism().ok().map(usize::from),
            "physical_memory_bytes": physical_memory_bytes(),
            "cgroup": read("/proc/self/cgroup"),
            "cgroup_cpu_max": read("/sys/fs/cgroup/cpu.max"),
            "cgroup_memory_max": read("/sys/fs/cgroup/memory.max"),
            "process_cpu_scope": "client_and_server",
            "target_rate_multiple": 3,
        })
    );
    let runtime = workloads::runtime();
    for repeat in 1..=REPEATS {
        for layout in [Layout::Shared, Layout::Separate] {
            let mut single = 0.0;
            for clients in [1, 4, 12] {
                let mut report = runtime.block_on(measure(&config, layout, clients, repeat));
                let rate = report["updates_per_second"].as_f64().expect("rate");
                if clients == 1 {
                    single = rate;
                }
                report["multiple_of_one_client"] = json!(rate / single);
                println!("{report}");
            }
        }
    }
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
}

fn physical_memory_bytes() -> Option<u64> {
    if cfg!(target_os = "macos") {
        let output = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        return std::str::from_utf8(&output.stdout)
            .ok()?
            .trim()
            .parse()
            .ok();
    }
    let info = read("/proc/meminfo")?;
    let total = info
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    total
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

fn process_cpu_ns() -> u128 {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    u128::try_from(time.tv_sec).expect("CPU seconds") * 1_000_000_000
        + u128::try_from(time.tv_nsec).expect("CPU nanoseconds")
}

fn open(path: &Path, config: &CassieRuntimeConfig) -> Cassie {
    let cassie = Cassie::new_local_with_data_dir_and_config(path, config.clone())
        .expect("open local storage");
    cassie.startup().expect("start Cassie");
    assert_eq!(cassie.runtime().limits().max_query_workers, WORKERS);
    cassie
}

fn seed(cassie: &Cassie, tables: &[String]) {
    let session = cassie.create_session("root", None);
    let values = (1..=ROWS)
        .map(|id| format!("({id}, 0)"))
        .collect::<Vec<_>>()
        .join(", ");
    for table in tables {
        let create = format!("CREATE TABLE {table} (id INT PRIMARY KEY, v INT NOT NULL)");
        cassie
            .execute_sql(&session, &create, vec![])
            .expect("create table");
        let insert = format!("INSERT INTO {table} VALUES {values}");
        let result = cassie
            .execute_sql(&session, &insert, vec![])
            .expect("seed table");
        assert_eq!(result.affected_rows(), u64::try_from(ROWS).unwrap());
    }
}

struct Writer {
    client: usize,
    table: usize,
    offset: usize,
    sql: [String; KEYS],
    seed: u32,
    counts: [u64; KEYS],
    latency_ns: Vec<u64>,
}

impl Writer {
    fn new(client: usize, layout: Layout, tables: &[String], repeat: u32) -> Self {
        let (table, offset) = layout.target(client);
        let sql = std::array::from_fn(|key| {
            let id = offset + key + 1;
            format!("UPDATE {} SET v = v + 1 WHERE id = {id}", tables[table])
        });
        Self {
            client,
            table,
            offset,
            sql,
            seed: repeat * 100 + u32::try_from(client).unwrap(),
            counts: [0; KEYS],
            latency_ns: Vec::new(),
        }
    }

    async fn update(&mut self, client: &Client, deadline: Instant) {
        let mut state = self.seed;
        // Reproduce each client's key stream for both layouts, even if their
        // measured rates differ. Every client owns a disjoint set of ten IDs.
        while Instant::now() < deadline {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let key = usize::try_from(state).unwrap() % KEYS;
            let started = Instant::now();
            let messages = client
                .simple_query(&self.sql[key])
                .await
                .expect("simple UPDATE");
            let latency = started.elapsed();
            assert!(matches!(
                messages.as_slice(),
                [SimpleQueryMessage::CommandComplete(1)]
            ));
            self.counts[key] += 1;
            self.latency_ns
                .push(u64::try_from(latency.as_nanos()).unwrap());
        }
        assert!(
            !self.latency_ns.is_empty(),
            "client {} made no progress",
            self.client
        );
    }
}

fn expected_rows(writers: &[Writer], tables: &[String]) -> Vec<Vec<u64>> {
    let mut expected = vec![vec![0; ROWS]; tables.len()];
    for writer in writers {
        let rows = &mut expected[writer.table];
        for (key, count) in writer.counts.iter().enumerate() {
            rows[writer.offset + key] += count;
        }
        assert_eq!(
            writer.counts.iter().sum::<u64>(),
            u64::try_from(writer.latency_ns.len()).unwrap()
        );
    }
    expected
}

fn verify(cassie: &Cassie, tables: &[String], expected: &[Vec<u64>]) -> Vec<u64> {
    let session = cassie.create_session("root", None);
    tables
        .iter()
        .zip(expected)
        .map(|(table, counts)| {
            let sql = format!("SELECT id, v FROM {table} ORDER BY id");
            let result = cassie
                .execute_sql(&session, &sql, vec![])
                .expect("read committed rows");
            assert_eq!(result.rows().len(), ROWS);
            let mut sum = 0;
            for (index, (row, count)) in result.rows().iter().zip(counts).enumerate() {
                let [Value::Int64(id), Value::Int64(value)] = row.as_slice() else {
                    panic!("expected integer id and v in {table}");
                };
                assert_eq!(*id, i64::try_from(index + 1).unwrap());
                let value = u64::try_from(*value).unwrap();
                assert_eq!(value, *count, "{table} row {}", index + 1);
                sum += value;
            }
            sum
        })
        .collect()
}

fn worker<'a>(pgwire: &'a PgwireSnapshot, operation: &str, updates: u64) -> &'a PgwireWorkerTotals {
    let totals = &pgwire.worker_observations[operation];
    assert_eq!(totals.workers, updates, "{operation}");
    assert_eq!(totals.workers_without_observation, 0);
    assert_eq!(totals.native_failures, 0);
    assert_eq!(totals.native_unknown_outcomes, 0);
    totals
}

fn diagnostics(pgwire: &PgwireSnapshot, updates: u64) -> Json {
    let admission = &pgwire.query_worker_admission;
    assert_eq!(
        admission.immediate_grants + admission.queued_grants,
        updates
    );
    assert_eq!(admission.queued_cancellations, 0);
    assert_eq!(admission.queued_deadlines, 0);
    assert_eq!(pgwire.simple_queries_total, updates);
    assert_eq!(pgwire.extended_queries_total, 0);
    let copy_parse = worker(pgwire, "pgwire_copy_parse", updates);
    let statement = worker(pgwire, "pgwire_simple_query", updates);
    let commit = worker(pgwire, "pgwire_implicit_commit", updates);
    assert!(commit.native_primary_attempts >= updates);
    // Service includes the native and post-commit times; the totals overlap.
    json!({
        "admission": admission,
        "copy_parse_worker": copy_parse,
        "statement_worker": statement,
        "commit_worker": commit,
    })
}

fn summarize(writers: &[Writer], elapsed: Duration, cpu_ns: u128) -> Json {
    let mut samples: Vec<_> = writers
        .iter()
        .flat_map(|writer| writer.latency_ns.iter().copied())
        .collect();
    samples.sort_unstable();
    let n = samples.len();
    let p50 = u64::midpoint(samples[(n - 1) / 2], samples[n / 2]);
    let p95 = samples[(n * 95).div_ceil(100) - 1];
    let reports: Vec<_> = writers
        .iter()
        .map(|writer| {
            json!({
                "client": writer.client,
                "table_index": writer.table,
                "first_id": writer.offset + 1,
                "seed": writer.seed,
                "updates": writer.latency_ns.len(),
                "updates_per_key": writer.counts,
                "latency_ns": writer.latency_ns,
            })
        })
        .collect();
    json!({
        "event": "writer_scaling_sample",
        "clients": writers.len(),
        "elapsed_ns": elapsed.as_nanos(),
        "cpu_ns": cpu_ns,
        "cpu_cores_used": Duration::from_nanos(u64::try_from(cpu_ns).unwrap()).as_secs_f64() / elapsed.as_secs_f64(),
        "updates": n,
        "updates_per_second": f64::from(u32::try_from(n).unwrap()) / elapsed.as_secs_f64(),
        "p50_ns": p50,
        "p95_ns": p95,
        "client_reports": reports,
    })
}

async fn measure(
    config: &CassieRuntimeConfig,
    layout: Layout,
    clients: usize,
    repeat: u32,
) -> Json {
    let path = workloads::benchmark_data_dir("writer-scaling");
    let _cleanup = fixture_dir::FixtureDir::new(&path);
    let tables = layout.tables(clients);
    let cassie = Arc::new(open(&path, config));
    seed(&cassie, &tables);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind pgwire");
    let (mut server, client, driver) = PgwireListener::start(listener, Arc::clone(&cassie), config)
        .await
        .expect("start pgwire");
    let connection = PgwireClientConfig::new(server.port(), config);
    let mut connections = vec![(client, driver)];
    for _ in 1..clients {
        connections.push(connection.connect().await.expect("connect writer"));
    }
    let mut writers: Vec<_> = (0..clients)
        .map(|index| Writer::new(index, layout, &tables, repeat))
        .collect();
    let before = cassie.runtime().snapshot();
    let initial_epoch = cassie.midge.data_epoch().expect("initial data epoch");
    assert_eq!(before.pgwire.simple_queries_total, 0);
    assert_eq!(before.pgwire.query_worker_admission.immediate_grants, 0);
    assert_eq!(before.pgwire.query_worker_admission.queued_grants, 0);

    // All connections are authenticated before the common window. Drain every
    // in-flight UPDATE and include its latency and the drain in elapsed time.
    let cpu_start = process_cpu_ns();
    let started = Instant::now();
    let deadline = started + WINDOW;
    let work = writers
        .iter_mut()
        .zip(&connections)
        .map(|(writer, (client, _))| writer.update(client, deadline));
    tokio::time::timeout(Duration::from_secs(60), join_all(work))
        .await
        .expect("writer drain");
    let elapsed = started.elapsed();
    let cpu_ns = process_cpu_ns() - cpu_start;
    let measured = cassie.runtime().snapshot();
    assert_eq!(measured.runtime.query_admission_rejections, 0);
    assert_eq!(measured.query.errors_total, 0);
    assert_eq!(measured.execution_result_cache.hits, 0);
    let mut report = summarize(&writers, elapsed, cpu_ns);
    let updates = report["updates"].as_u64().expect("completed updates");
    report["diagnostics"] = diagnostics(&measured.pgwire, updates);
    report["repeat"] = json!(repeat);
    report["layout"] = json!(layout.name());

    for (client, driver) in connections {
        drop(client);
        driver.await.expect("pgwire client shutdown");
    }
    server.shutdown().await.expect("pgwire shutdown");
    let idle = cassie.runtime().snapshot();
    assert_eq!(idle.pgwire.active_sessions, 0);
    assert_eq!(idle.runtime.running_queries, 0);
    assert_eq!(idle.runtime.active_operator_workers, 0);

    let expected = expected_rows(&writers, &tables);
    let sums = verify(&cassie, &tables, &expected);
    assert_eq!(sums.iter().sum::<u64>(), updates);
    // One successful autocommit UPDATE advances the data epoch exactly once.
    // Read it outside the timed window and verify it again after reopening.
    let final_epoch = cassie.midge.data_epoch().expect("committed data epoch");
    assert_eq!(final_epoch, initial_epoch + updates);
    cassie.shutdown();
    drop(cassie);
    let reopened = open(&path, config);
    let recovered = verify(&reopened, &tables, &expected);
    assert_eq!(sums, recovered);
    let recovered_epoch = reopened.midge.data_epoch().expect("recovered data epoch");
    assert_eq!(recovered_epoch, final_epoch);
    reopened.shutdown();
    report["initial_data_epoch"] = json!(initial_epoch);
    report["committed_data_epoch"] = json!(final_epoch);
    report["reopened_data_epoch"] = json!(recovered_epoch);
    report["table_sums"] = json!(sums);
    report["reopened_table_sums"] = json!(recovered);
    report
}

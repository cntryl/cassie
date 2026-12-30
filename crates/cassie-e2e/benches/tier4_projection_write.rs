//! Fresh-process pgwire projection-write diagnostic. Each sample includes one complete acknowledgement.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use num_traits::ToPrimitive;
use serde_json::json;
use tokio_postgres::{Client, NoTls, Statement};

#[path = "tier4_projection_write/empty_query.rs"]
mod empty_query;
#[path = "tier4_projection_write/network.rs"]
mod network;
#[path = "tier4_projection_write/verification.rs"]
mod verification;

const DEFAULT_WARMUPS: usize = 200;
const DEFAULT_SAMPLES: usize = 1_000;
const PASSWORD: &str = "projection-benchmark";

fn setting(name: &str, default: &str, choices: &[&str]) -> String {
    let value = std::env::var(name).unwrap_or_else(|_| default.to_owned());
    assert!(choices.contains(&value.as_str()), "invalid {name}: {value}");
    value
}

fn median(samples: &[u128]) -> u128 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        let low = sorted[middle - 1];
        low + (sorted[middle] - low) / 2
    } else {
        sorted[middle]
    }
}

fn percentile(samples: &[u128], percentile: usize) -> u128 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len().saturating_mul(percentile).div_ceil(100) - 1]
}

fn read_native_metrics(
    instance: Option<&Arc<Cassie>>,
) -> Result<Option<serde_json::Value>, Box<dyn std::error::Error>> {
    #[cfg(feature = "replay-benchmark-observation")]
    {
        instance
            .map(|cassie| {
                Ok(serde_json::to_value(
                    cassie.midge.native_durability_metrics()?,
                )?)
            })
            .transpose()
    }
    #[cfg(not(feature = "replay-benchmark-observation"))]
    {
        let _ = instance;
        Ok(None)
    }
}

fn require_one(actual: u64, operation: &str) -> std::io::Result<()> {
    if actual == 1 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{operation} affected {actual} rows; expected 1"
        )))
    }
}

fn report_failure(
    identity: &serde_json::Value,
    stage: &str,
    iteration: usize,
    warmups: usize,
    elapsed_ns: Option<u128>,
    error: &dyn std::error::Error,
    evidence: (&[u128], &[[u128; 5]], &[Vec<serde_json::Value>]),
) {
    let (samples, phases, workers) = evidence;
    println!(
        "{}",
        json!({
            "status": "invalid", "run": identity, "stage": stage,
            "failed_iteration": iteration, "failed_in_warmup": iteration < warmups,
            "failed_elapsed_ns": elapsed_ns.map(|value| value.to_string()),
            "error": format!("{error:?}"), "errors": 1,
            "completed_samples_ns": samples.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "completed_exchange_samples_ns": phases.iter().map(|p| p.map(|n| n.to_string())).collect::<Vec<_>>(),
            "completed_worker_observation_samples": workers
        })
    );
}

struct ExchangeTrace<'a> {
    instrument: bool,
    observer: Option<&'a Cassie>,
    start: Option<Instant>,
    phases: [u128; 5],
    observations: Vec<serde_json::Value>,
}

impl<'a> ExchangeTrace<'a> {
    fn new(instrument: bool, observer: Option<&'a Cassie>) -> Self {
        let mut trace = Self {
            instrument,
            observer,
            start: None,
            phases: [0; 5],
            observations: Vec::new(),
        };
        trace.snapshot();
        trace.start = instrument.then(Instant::now);
        trace
    }

    fn snapshot(&mut self) {
        #[cfg(feature = "replay-benchmark-observation")]
        if let Some(cassie) = self.observer {
            self.observations
                .push(json!(cassie.runtime().pgwire_worker_observations()));
        }
        #[cfg(not(feature = "replay-benchmark-observation"))]
        let _ = self.observer;
    }

    fn finish_exchange(&mut self, index: usize) {
        if self.instrument {
            self.phases[index] = self
                .start
                .expect("instrumented exchange start")
                .elapsed()
                .as_nanos();
        }
        self.snapshot();
        self.start = self.instrument.then(Instant::now);
    }
}

async fn transaction(
    client: &Client,
    insert: &Statement,
    checkpoint: &Statement,
    replayable: bool,
    no_write: bool,
    sequence: i64,
    trace: &mut ExchangeTrace<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    client.batch_execute("BEGIN").await?;
    trace.finish_exchange(0);
    let mode = if replayable { "replayable" } else { "strict" };
    client
        .batch_execute(&format!(
            "SET LOCAL cassie.projection_write_mode = '{mode}'"
        ))
        .await?;
    trace.finish_exchange(1);
    if no_write {
        let row = client.query_one(insert, &[&"title"]).await?;
        if row.try_get::<_, &str>(0)? != "title" {
            return Err(std::io::Error::other("incorrect prepared payload echo").into());
        }
    } else {
        require_one(client.execute(insert, &[&"title"]).await?, "insert")?;
    }
    trace.finish_exchange(2);
    if no_write {
        let row = client.query_one(checkpoint, &[&sequence]).await?;
        if row.try_get::<_, i64>(0)? != sequence {
            return Err(std::io::Error::other("incorrect prepared checkpoint echo").into());
        }
    } else {
        require_one(
            client.execute(checkpoint, &[&sequence]).await?,
            "checkpoint update",
        )?;
    }
    trace.finish_exchange(3);
    client.batch_execute("COMMIT").await?;
    trace.finish_exchange(4);
    Ok(())
}

fn worker_observation_enabled(workload: &str) -> Result<bool, Box<dyn std::error::Error>> {
    let enabled = setting(
        "CASSIE_PROJECTION_BENCH_WORKER_OBSERVATIONS",
        "no",
        &["yes", "no"],
    ) == "yes";
    if enabled && (!cfg!(feature = "replay-benchmark-observation") || workload != "transaction") {
        return Err(std::io::Error::other(
            "worker observations require the observation feature and transaction workload",
        )
        .into());
    }
    Ok(enabled)
}

fn workload_settings() -> (String, bool) {
    let workload = setting(
        "CASSIE_PROJECTION_BENCH_WORKLOAD",
        "transaction",
        &[
            "transaction",
            "no_write",
            empty_query::WORKLOAD,
            "insert_transaction",
            "autocommit",
            "single_request",
            "network",
        ],
    );
    let instrument = setting("CASSIE_PROJECTION_BENCH_INSTRUMENT", "no", &["yes", "no"]) == "yes";
    assert!(
        !instrument
            || matches!(
                workload.as_str(),
                "transaction" | "no_write" | empty_query::WORKLOAD
            ),
        "exchange timing applies only to five-exchange workloads"
    );
    (workload, instrument)
}

struct Settings {
    storage: String,
    mode: String,
    shape: String,
    workload: String,
    instrument: bool,
    observe_workers: bool,
    seed: usize,
    warmups: usize,
    sample_count: usize,
    delay_us: u64,
    remote: Option<SocketAddr>,
    server_source: Option<String>,
    source: String,
    fail_after: Option<usize>,
    identity: serde_json::Value,
}

impl Settings {
    fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let storage = setting(
            "CASSIE_PROJECTION_BENCH_STORAGE",
            "local",
            &["local", "memory", "cloud-simulated"],
        );
        let mode = setting(
            "CASSIE_PROJECTION_BENCH_MODE",
            "replayable",
            &["replayable", "strict"],
        );
        let shape = setting(
            "CASSIE_PROJECTION_BENCH_SHAPE",
            "unindexed",
            &["indexed", "unindexed"],
        );
        let (workload, instrument) = workload_settings();
        let observe_workers = worker_observation_enabled(&workload)?;
        let seed: usize = std::env::var("CASSIE_PROJECTION_BENCH_SEED")
            .unwrap_or_else(|_| "0".to_owned())
            .parse()?;
        let warmups: usize = std::env::var("CASSIE_PROJECTION_BENCH_WARMUPS")
            .unwrap_or_else(|_| DEFAULT_WARMUPS.to_string())
            .parse()?;
        let sample_count: usize = std::env::var("CASSIE_PROJECTION_BENCH_SAMPLES")
            .unwrap_or_else(|_| DEFAULT_SAMPLES.to_string())
            .parse()?;
        assert!(
            warmups > 0 && sample_count > 0,
            "warmups and samples must be positive"
        );
        let delay_us: u64 = std::env::var("CASSIE_PROJECTION_BENCH_DELAY_US")
            .unwrap_or_else(|_| "0".to_owned())
            .parse()?;
        let remote: Option<SocketAddr> = std::env::var("CASSIE_PROJECTION_BENCH_REMOTE")
            .ok()
            .map(|v| v.parse())
            .transpose()?;
        if observe_workers && remote.is_some() {
            return Err(
                std::io::Error::other("worker observations require the in-process server").into(),
            );
        }
        let server_source = if remote.is_some() {
            Some(
                std::env::var("CASSIE_PROJECTION_BENCH_SERVER_SOURCE")
                    .expect("set remote server source and build identity"),
            )
        } else {
            None
        };
        let source = std::env::var("CASSIE_PROJECTION_BENCH_SOURCE")
            .expect("set exact source/build identity");
        let fail_after: Option<usize> =
            std::env::var("CASSIE_PROJECTION_BENCH_FAILURE_PROBE_AFTER")
                .ok()
                .map(|value| value.parse())
                .transpose()?;
        if fail_after.is_some_and(|value| value >= sample_count) {
            return Err(std::io::Error::other(
                "failure probe count must be less than sample count",
            )
            .into());
        }
        let mut settings = Self {
            storage,
            mode,
            shape,
            workload,
            instrument,
            observe_workers,
            seed,
            warmups,
            sample_count,
            delay_us,
            remote,
            server_source,
            source,
            fail_after,
            identity: serde_json::Value::Null,
        };
        settings.identity = settings.make_identity();
        Ok(settings)
    }

    fn declared_mode(&self) -> &str {
        match self.workload.as_str() {
            "autocommit" => "default_autocommit",
            "insert_transaction" => "default_explicit_transaction",
            "network" | empty_query::WORKLOAD => "not_applicable",
            _ => &self.mode,
        }
    }

    fn writes_rows(&self) -> bool {
        !matches!(
            self.workload.as_str(),
            "network" | "no_write" | empty_query::WORKLOAD
        )
    }

    fn expected_counts(&self) -> (usize, usize) {
        let iterations = self.warmups + self.sample_count;
        let writes = if self.writes_rows() { iterations } else { 0 };
        let checkpoint = if matches!(self.workload.as_str(), "transaction" | "single_request") {
            iterations
        } else {
            0
        };
        (writes, checkpoint)
    }

    fn make_identity(&self) -> serde_json::Value {
        json!({ "source": self.source, "server_source": self.server_source, "storage": self.storage,
            "storage_evidence": if self.remote.is_some() { "operator_asserted_external" } else { "explicit_constructor" },
            "requested_transaction_mode": self.mode,
            "effective_declared_mode": self.declared_mode(),
            "shape": self.shape, "workload": self.workload, "seed_rows": self.seed,
            "warmups": self.warmups, "sample_count": self.sample_count, "delay_us": self.delay_us,
            "topology": if self.remote.is_some() { "external server" } else { "same process client and server" },
            "failure_probe_after": self.fail_after, "worker_observations": self.observe_workers })
    }
}

struct Fixture {
    path: std::path::PathBuf,
    cassie: Option<Arc<Cassie>>,
    target: SocketAddr,
    shutdown: Option<Arc<Shutdown>>,
    server: Option<tokio::task::JoinHandle<Result<(), cassie_runtime::CassieError>>>,
    proxy: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    client: Client,
    connection: tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    insert: Statement,
    checkpoint: Statement,
}

impl Fixture {
    async fn open(settings: &Settings) -> Result<Self, Box<dyn std::error::Error>> {
        let storage = settings.storage.as_str();
        let shape = settings.shape.as_str();
        let seed = settings.seed;
        let remote = settings.remote;
        let delay_us = settings.delay_us;
        let path =
            std::env::temp_dir().join(format!("cassie-projection-write-{}", uuid::Uuid::new_v4()));
        let config = CassieRuntimeConfig {
            password: PASSWORD.to_owned(),
            ..CassieRuntimeConfig::default()
        };
        let (cassie, target, shutdown, server) = if let Some(address) = remote {
            (None, address, None, None)
        } else {
            let instance = Arc::new(match storage {
                "memory" => Cassie::new_in_memory_with_config(config.clone())?,
                "cloud-simulated" => {
                    let midge = cassie_storage::adapter::Midge::new_cloud_simulated_for_test(
                        &path,
                        &config.database,
                        false,
                    )?;
                    Cassie::new_with_test_midge_and_config(Arc::new(midge), config.clone())?
                }
                _ => Cassie::new_local_with_data_dir_and_config(&path, config.clone())?,
            });
            instance.startup()?;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let signal = Arc::new(Shutdown::new());
            let handle = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&instance),
                config.clone(),
                Arc::clone(&signal),
            ));
            (Some(instance), address, Some(signal), Some(handle))
        };
        let (addr, proxy) = if delay_us == 0 {
            (target, None)
        } else {
            let (address, handle) = network::start(target, Duration::from_micros(delay_us)).await?;
            (address, Some(handle))
        };
        let (client, connection) = connect(addr, &config).await?;
        client
            .batch_execute("CREATE TABLE replay_bench (title TEXT)")
            .await?;
        client
            .batch_execute("CREATE TABLE replay_bench_checkpoint (position BIGINT)")
            .await?;
        client
            .batch_execute("INSERT INTO replay_bench_checkpoint (position) VALUES (0)")
            .await?;
        if shape == "indexed" {
            client
                .batch_execute(
                    "CREATE INDEX replay_bench_title_idx ON replay_bench USING btree (title)",
                )
                .await?;
        }
        if seed > 0 {
            let values = vec!["('seed')"; seed].join(", ");
            client
                .batch_execute(&format!("INSERT INTO replay_bench (title) VALUES {values}"))
                .await?;
        }
        let (first, second) = if settings.workload == "no_write" {
            ("SELECT $1::TEXT", "SELECT $1::BIGINT")
        } else {
            (
                "INSERT INTO replay_bench (title) VALUES ($1)",
                "UPDATE replay_bench_checkpoint SET position = $1",
            )
        };
        let insert = client.prepare(first).await?;
        let checkpoint = client.prepare(second).await?;
        Ok(Self {
            path,
            cassie,
            target,
            shutdown,
            server,
            proxy,
            client,
            connection,
            insert,
            checkpoint,
        })
    }

    async fn close(self) -> Result<(), Box<dyn std::error::Error>> {
        drop(self.insert);
        drop(self.checkpoint);
        drop(self.client);
        self.connection.await??;
        if let Some(handle) = self.proxy {
            handle.await??;
        }
        if let Some(signal) = self.shutdown {
            signal.request();
        }
        if let Some(handle) = self.server {
            handle.await??;
        }
        if let Some(instance) = self.cassie {
            instance.shutdown();
        }
        Ok(())
    }
}

async fn connect(
    addr: SocketAddr,
    config: &CassieRuntimeConfig,
) -> Result<
    (
        Client,
        tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    ),
    tokio_postgres::Error,
> {
    let (client, connection) = tokio_postgres::Config::new()
        .host(addr.ip().to_string())
        .port(addr.port())
        .user("root")
        .password(&config.password)
        .dbname(&config.database)
        .connect(NoTls)
        .await?;
    Ok((client, tokio::spawn(connection)))
}

async fn perform(
    settings: &Settings,
    fixture: &Fixture,
    sequence: i64,
    trace: &mut ExchangeTrace<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    match settings.workload.as_str() {
        "transaction" | "no_write" => {
            transaction(
                &fixture.client,
                &fixture.insert,
                &fixture.checkpoint,
                settings.mode == "replayable",
                settings.workload == "no_write",
                sequence,
                trace,
            )
            .await?;
        }
        "insert_transaction" => {
            fixture.client.batch_execute("BEGIN").await?;
            require_one(
                fixture.client.execute(&fixture.insert, &[&"title"]).await?,
                "insert",
            )?;
            fixture.client.batch_execute("COMMIT").await?;
        }
        "autocommit" => require_one(
            fixture.client.execute(&fixture.insert, &[&"title"]).await?,
            "autocommit insert",
        )?,
        "single_request" => {
            let mode_value = if settings.mode == "replayable" {
                "replayable"
            } else {
                "strict"
            };
            fixture.client.batch_execute(&format!("BEGIN; SET LOCAL cassie.projection_write_mode = '{mode_value}'; INSERT INTO replay_bench (title) VALUES ('title'); UPDATE replay_bench_checkpoint SET position = {sequence}; COMMIT")).await?;
        }
        "network" => {
            fixture.client.simple_query("SELECT 1").await?;
        }
        empty_query::WORKLOAD => empty_query::sample(&fixture.client, trace).await?,
        _ => unreachable!(),
    }
    Ok(())
}

struct Measurement {
    before: Option<serde_json::Value>,
    after: Option<serde_json::Value>,
    runtime_before: Option<serde_json::Value>,
    runtime_after: Option<serde_json::Value>,
    samples: Vec<u128>,
    phases: Vec<[u128; 5]>,
    worker_observations: Vec<Vec<serde_json::Value>>,
    measured_ns: u128,
    elapsed_including_warmup_ns: u128,
}

fn snapshot_or_report(
    cassie: Option<&Arc<Cassie>>,
    identity: &serde_json::Value,
    stage: &str,
    iteration: usize,
    warmups: usize,
    evidence: (&[u128], &[[u128; 5]], &[Vec<serde_json::Value>]),
) -> Result<Option<serde_json::Value>, Box<dyn std::error::Error>> {
    match read_native_metrics(cassie) {
        Ok(value) => Ok(value),
        Err(error) => {
            report_failure(identity, stage, iteration, warmups, None, &*error, evidence);
            Err(error)
        }
    }
}

async fn measure(
    settings: &Settings,
    fixture: &Fixture,
) -> Result<Measurement, Box<dyn std::error::Error>> {
    let warmups = settings.warmups;
    let sample_count = settings.sample_count;
    let fail_after = settings.fail_after;
    let observe_workers = settings.observe_workers;
    let instrument = settings.instrument;
    let identity = &settings.identity;
    let cassie = &fixture.cassie;
    let mut before = None;
    let mut runtime_before = None;
    let mut samples = Vec::with_capacity(sample_count);
    let mut phases = Vec::with_capacity(sample_count);
    let mut worker_observations = Vec::with_capacity(sample_count);
    let measured_start = Instant::now();
    let mut measurement_start = measured_start;
    for iteration in 0..(warmups + sample_count) {
        if iteration == warmups {
            before = snapshot_or_report(
                cassie.as_ref(),
                identity,
                "native_snapshot_before",
                iteration,
                warmups,
                (&samples, &phases, &worker_observations),
            )?;
            runtime_before = cassie.as_ref().map(|instance| instance.metrics());
            measurement_start = Instant::now();
        }
        if iteration >= warmups && fail_after == Some(samples.len()) {
            let error = std::io::Error::other("injected benchmark reporting probe");
            report_failure(
                identity,
                "injected_failure_probe",
                iteration,
                warmups,
                None,
                &error,
                (&samples, &phases, &worker_observations),
            );
            return Err(error.into());
        }
        let sequence = i64::try_from(iteration + 1)?;
        let start = Instant::now();
        let observer = if observe_workers && iteration >= warmups {
            cassie.as_deref()
        } else {
            None
        };
        let mut trace = ExchangeTrace::new(instrument, observer);
        let result = perform(settings, fixture, sequence, &mut trace).await;
        let elapsed = start.elapsed().as_nanos();
        match result {
            Ok(()) => (),
            Err(error) => {
                report_failure(
                    identity,
                    "operation",
                    iteration,
                    warmups,
                    Some(elapsed),
                    &*error,
                    (&samples, &phases, &worker_observations),
                );
                return Err(error);
            }
        }
        if iteration >= warmups {
            samples.push(elapsed);
            if instrument {
                phases.push(trace.phases);
            }
            if observe_workers {
                worker_observations.push(trace.observations);
            }
        }
    }
    let measured_ns = measurement_start.elapsed().as_nanos();
    let elapsed_including_warmup_ns = measured_start.elapsed().as_nanos();
    let after = snapshot_or_report(
        cassie.as_ref(),
        identity,
        "native_snapshot_after",
        warmups + sample_count,
        warmups,
        (&samples, &phases, &worker_observations),
    )?;
    let runtime_after = cassie.as_ref().map(|instance| instance.metrics());
    Ok(Measurement {
        before,
        after,
        runtime_before,
        runtime_after,
        samples,
        phases,
        worker_observations,
        measured_ns,
        elapsed_including_warmup_ns,
    })
}

fn segment_summaries(
    settings: &Settings,
    samples: &[u128],
) -> (serde_json::Value, serde_json::Value) {
    let seed = settings.seed;
    let warmups = settings.warmups;
    let samples_before_512: Vec<_> = samples
        .iter()
        .enumerate()
        .filter_map(|(i, &sample)| {
            (seed
                + if settings.writes_rows() {
                    warmups + i + 1
                } else {
                    0
                }
                <= 512)
                .then_some(sample)
        })
        .collect();
    let samples_after_512: Vec<_> = samples
        .iter()
        .enumerate()
        .filter_map(|(i, &sample)| {
            (seed
                + if settings.writes_rows() {
                    warmups + i + 1
                } else {
                    0
                }
                > 512)
                .then_some(sample)
        })
        .collect();
    let segment = |values: &[u128]| {
        if values.is_empty() {
            json!(null)
        } else {
            json!({"count": values.len(), "p50_ns": median(values).to_string(), "p95_ns": percentile(values, 95).to_string()})
        }
    };
    (segment(&samples_before_512), segment(&samples_after_512))
}

fn make_report(
    settings: &Settings,
    fixture: &Fixture,
    measurement: Measurement,
    actual_rows: usize,
    actual_checkpoint: usize,
) -> serde_json::Value {
    let Settings {
        storage,
        mode,
        shape,
        workload,
        instrument,
        observe_workers,
        seed,
        warmups,
        sample_count,
        delay_us,
        remote,
        server_source,
        source,
        ..
    } = settings;
    let (seed, warmups, sample_count) = (*seed, *warmups, *sample_count);
    let (instrument, observe_workers, delay_us, remote) =
        (*instrument, *observe_workers, *delay_us, *remote);
    let path = &fixture.path;
    let target = fixture.target;
    let Measurement {
        before,
        after,
        runtime_before,
        runtime_after,
        samples,
        phases,
        worker_observations,
        measured_ns,
        elapsed_including_warmup_ns,
    } = measurement;
    let (writes, _) = settings.expected_counts();
    let (below_cutoff, above_cutoff) = segment_summaries(settings, &samples);
    let mut report = json!({
        "source": source, "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "status": "valid", "storage": storage, "storage_evidence": if remote.is_some() { "operator_asserted_external" } else { "explicit_constructor" }, "storage_path": if remote.is_some() { None } else { Some(&path) },
        "requested_transaction_mode": mode, "effective_declared_mode": settings.declared_mode(), "shape": shape, "workload": workload,
        "topology": if remote.is_some() { "external server" } else { "same process client and server" }, "target": target.to_string(), "server_source": server_source, "proxy_delay_per_forwarded_read_us": delay_us,
        "instrumented_exchange_timings": instrument, "worker_observations_enabled": observe_workers, "seed_rows": seed, "warmup_rows": if writes == 0 { 0 } else { warmups },
        "measured_start_rows": seed + if writes == 0 { 0 } else { warmups }, "final_rows": seed + writes,
        "warmups": warmups, "samples": sample_count, "p50_ns": median(&samples).to_string(), "p95_ns": percentile(&samples, 95).to_string(),
        "at_or_below_512_final_rows": below_cutoff, "above_512_final_rows": above_cutoff,
        "measured_ns": measured_ns.to_string(), "elapsed_including_warmup_ns": elapsed_including_warmup_ns.to_string(),
        "operation_unit": match workload.as_str() {
            "network" => "query",
            "autocommit" => "insert",
            empty_query::WORKLOAD => "five_empty_queries",
            _ => "transaction",
        },
        "operations_per_second": sample_count.to_f64().expect("sample count fits f64") / (measured_ns.to_f64().expect("duration fits f64") / 1e9), "errors": 0,
        "verified_row_count": actual_rows, "verified_checkpoint": actual_checkpoint
    });
    let evidence = json!({
        "raw_samples_ns": samples.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "exchange_samples_ns": phases.iter().map(|p| p.map(|n| n.to_string())).collect::<Vec<_>>(),
        "worker_observation_samples": worker_observations,
        "native_before": before, "native_after": after, "runtime_before": runtime_before, "runtime_after": runtime_after,
        "counter_scope": "native_before/native_after are engine-wide and include background work; worker observations are attributed to each worker thread and exclude background work"
    });
    if let serde_json::Value::Object(evidence) = evidence {
        report
            .as_object_mut()
            .expect("report object")
            .extend(evidence);
    }
    report
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let settings = Settings::load()?;
    let empty_query = settings.workload == empty_query::WORKLOAD;
    if empty_query
        && (!settings.instrument
            || settings.remote.is_none()
            || settings.delay_us != 0
            || settings.seed != 0)
    {
        return Err(std::io::Error::other(
            "empty-query timing requires instrumentation, an external server, zero seed and no proxy",
        ).into());
    }
    if setting(
        "CASSIE_PROJECTION_BENCH_VERIFY_REOPEN",
        "no",
        &["yes", "no"],
    ) == "yes"
    {
        return verify_reopen(&settings).await;
    }
    let fixture = Fixture::open(&settings).await?;
    let measurement = measure(&settings, &fixture).await?;
    let (writes, expected_checkpoint) = settings.expected_counts();
    let (actual_rows, actual_checkpoint) =
        match verification::verify(&fixture.client, settings.seed, writes, expected_checkpoint)
            .await
        {
            Ok(values) => values,
            Err(error) => {
                report_failure(
                    &settings.identity,
                    "verification",
                    settings.warmups + settings.sample_count,
                    settings.warmups,
                    None,
                    &*error,
                    (
                        &measurement.samples,
                        &measurement.phases,
                        &measurement.worker_observations,
                    ),
                );
                return Err(error);
            }
        };
    let mut report = make_report(
        &settings,
        &fixture,
        measurement,
        actual_rows,
        actual_checkpoint,
    );
    if empty_query {
        empty_query::verify_wire(fixture.target).await?;
        report["empty_query_control"] =
            empty_query::receipt(settings.warmups + settings.sample_count);
    }
    match fixture.close().await {
        Ok(()) => {
            println!("{report}");
            Ok(())
        }
        Err(error) => {
            report["status"] = json!("invalid");
            report["stage"] = json!("fixture_close");
            report["error"] = json!(format!("{error:?}"));
            report["errors"] = json!(1);
            println!("{report}");
            Err(error)
        }
    }
}

async fn verify_reopen(settings: &Settings) -> Result<(), Box<dyn std::error::Error>> {
    let address = settings
        .remote
        .ok_or_else(|| std::io::Error::other("reopen verification requires a remote address"))?;
    let config = CassieRuntimeConfig {
        password: PASSWORD.to_owned(),
        ..CassieRuntimeConfig::default()
    };
    let (client, connection) = connect(address, &config).await?;
    let (writes, checkpoint) = settings.expected_counts();
    let verified = verification::verify(&client, settings.seed, writes, checkpoint).await;
    drop(client);
    connection.await??;
    let (rows, checkpoint) = verified?;
    println!(
        "{}",
        json!({
            "record": "reopened_verification", "status": "valid", "target": address.to_string(),
            "run": settings.identity, "verified_row_count": rows, "verified_checkpoint": checkpoint
        })
    );
    Ok(())
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    if let Err(error) = runtime.block_on(run()) {
        eprintln!("projection benchmark failed: {error:?}");
        std::process::exit(1);
    }
}

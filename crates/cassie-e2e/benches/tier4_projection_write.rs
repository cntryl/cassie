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

#[path = "tier4_projection_write/network.rs"]
mod network;

const DEFAULT_WARMUPS: usize = 200;
const DEFAULT_SAMPLES: usize = 1_000;

fn setting(name: &str, default: &str, choices: &[&str]) -> String {
    let value = std::env::var(name).unwrap_or_else(|_| default.to_owned());
    assert!(choices.contains(&value.as_str()), "invalid {name}: {value}");
    value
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

async fn transaction(
    client: &Client,
    insert: &Statement,
    checkpoint: &Statement,
    replayable: bool,
    sequence: i64,
    instrument: bool,
) -> Result<[u128; 5], tokio_postgres::Error> {
    let mut phases = [0; 5];
    let mut start = Instant::now();
    client.batch_execute("BEGIN").await?;
    if instrument {
        phases[0] = start.elapsed().as_nanos();
        start = Instant::now();
    }
    let mode = if replayable { "replayable" } else { "strict" };
    client
        .batch_execute(&format!(
            "SET LOCAL cassie.projection_write_mode = '{mode}'"
        ))
        .await?;
    if instrument {
        phases[1] = start.elapsed().as_nanos();
        start = Instant::now();
    }
    assert_eq!(client.execute(insert, &[&"title"]).await?, 1);
    if instrument {
        phases[2] = start.elapsed().as_nanos();
        start = Instant::now();
    }
    assert_eq!(client.execute(checkpoint, &[&sequence]).await?, 1);
    if instrument {
        phases[3] = start.elapsed().as_nanos();
        start = Instant::now();
    }
    client.batch_execute("COMMIT").await?;
    if instrument {
        phases[4] = start.elapsed().as_nanos();
    }
    Ok(phases)
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let storage = setting(
        "CASSIE_PROJECTION_BENCH_STORAGE",
        "local",
        &["local", "memory"],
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
    let workload = setting(
        "CASSIE_PROJECTION_BENCH_WORKLOAD",
        "transaction",
        &["transaction", "autocommit", "single_request", "network"],
    );
    let instrument = setting("CASSIE_PROJECTION_BENCH_INSTRUMENT", "no", &["yes", "no"]) == "yes";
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
    let server_source = if remote.is_some() {
        Some(
            std::env::var("CASSIE_PROJECTION_BENCH_SERVER_SOURCE")
                .expect("set remote server source and build identity"),
        )
    } else {
        None
    };
    let source =
        std::env::var("CASSIE_PROJECTION_BENCH_SOURCE").expect("set exact source/build identity");
    let path =
        std::env::temp_dir().join(format!("cassie-projection-write-{}", uuid::Uuid::new_v4()));
    let config = CassieRuntimeConfig {
        password: "projection-benchmark".to_owned(),
        ..CassieRuntimeConfig::default()
    };
    let (cassie, target, shutdown, server) = if let Some(address) = remote {
        (None, address, None, None)
    } else {
        let instance = Arc::new(if storage == "memory" {
            Cassie::new_in_memory_with_config(config.clone())?
        } else {
            Cassie::new_local_with_data_dir_and_config(&path, config.clone())?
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
    let (client, connection) = tokio_postgres::Config::new()
        .host(&addr.ip().to_string())
        .port(addr.port())
        .user("root")
        .password(&config.password)
        .dbname(&config.database)
        .connect(NoTls)
        .await?;
    let connection = tokio::spawn(connection);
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
    let insert = client
        .prepare("INSERT INTO replay_bench (title) VALUES ($1)")
        .await?;
    let checkpoint = client
        .prepare("UPDATE replay_bench_checkpoint SET position = $1")
        .await?;
    let mut before = None;
    let mut runtime_before = None;
    let mut samples = Vec::with_capacity(sample_count);
    let mut phases = Vec::with_capacity(sample_count);
    let measured_start = Instant::now();
    let mut measurement_start = measured_start;
    for iteration in 0..(warmups + sample_count) {
        if iteration == warmups {
            before = read_native_metrics(cassie.as_ref())?;
            runtime_before = cassie.as_ref().map(|instance| instance.metrics());
            measurement_start = Instant::now();
        }
        let sequence = i64::try_from(iteration + 1)?;
        let start = Instant::now();
        let timings = match workload.as_str() {
            "transaction" => {
                transaction(
                    &client,
                    &insert,
                    &checkpoint,
                    mode == "replayable",
                    sequence,
                    instrument,
                )
                .await?
            }
            "autocommit" => {
                assert_eq!(client.execute(&insert, &[&"title"]).await?, 1);
                [0; 5]
            }
            "single_request" => {
                let mode_value = if mode == "replayable" {
                    "replayable"
                } else {
                    "strict"
                };
                client.batch_execute(&format!("BEGIN; SET LOCAL cassie.projection_write_mode = '{mode_value}'; INSERT INTO replay_bench (title) VALUES ('title'); UPDATE replay_bench_checkpoint SET position = {sequence}; COMMIT")).await?;
                [0; 5]
            }
            "network" => {
                client.simple_query("SELECT 1").await?;
                [0; 5]
            }
            _ => unreachable!(),
        };
        let elapsed = start.elapsed().as_nanos();
        if iteration >= warmups {
            samples.push(elapsed);
            if instrument {
                phases.push(timings);
            }
        }
    }
    let measured_ns = measurement_start.elapsed().as_nanos();
    let after = read_native_metrics(cassie.as_ref())?;
    let runtime_after = cassie.as_ref().map(|instance| instance.metrics());
    let writes = if workload == "network" {
        0
    } else {
        warmups + sample_count
    };
    let count_rows = client
        .simple_query("SELECT COUNT(*) FROM replay_bench")
        .await?;
    let actual_rows = count_rows
        .iter()
        .find_map(|message| match message {
            tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
            _ => None,
        })
        .expect("row count result")
        .parse::<usize>()?;
    assert_eq!(
        actual_rows,
        seed + writes,
        "all expected inserts are visible"
    );
    let checkpoint_rows = client
        .simple_query("SELECT position FROM replay_bench_checkpoint")
        .await?;
    let actual_checkpoint = checkpoint_rows
        .iter()
        .find_map(|message| match message {
            tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
            _ => None,
        })
        .expect("checkpoint result")
        .parse::<usize>()?;
    let expected_checkpoint = if workload == "transaction" || workload == "single_request" {
        warmups + sample_count
    } else {
        0
    };
    assert_eq!(
        actual_checkpoint, expected_checkpoint,
        "checkpoint includes all transactions"
    );
    let samples_before_512: Vec<_> = samples
        .iter()
        .enumerate()
        .filter_map(|(i, &sample)| {
            (seed
                + if workload == "network" {
                    0
                } else {
                    warmups + i + 1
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
                + if workload == "network" {
                    0
                } else {
                    warmups + i + 1
                }
                > 512)
                .then_some(sample)
        })
        .collect();
    let segment = |values: &[u128]| {
        if values.is_empty() {
            json!(null)
        } else {
            json!({"count": values.len(), "p50_ns": percentile(values, 50).to_string(), "p95_ns": percentile(values, 95).to_string()})
        }
    };
    println!(
        "{}",
        json!({
            "source": source, "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
            "storage": storage, "storage_path": if remote.is_some() { None } else { Some(&path) }, "mode": mode, "shape": shape, "workload": workload,
            "topology": if remote.is_some() { "external server" } else { "same process client and server" }, "target": target.to_string(), "server_source": server_source, "proxy_delay_per_forwarded_read_us": delay_us,
            "instrumented_exchange_timings": instrument, "seed_rows": seed, "warmup_rows": if writes == 0 { 0 } else { warmups },
            "measured_start_rows": seed + if writes == 0 { 0 } else { warmups }, "final_rows": seed + writes,
            "warmups": warmups, "samples": sample_count, "p50_ns": percentile(&samples, 50).to_string(), "p95_ns": percentile(&samples, 95).to_string(),
            "at_or_below_512_final_rows": segment(&samples_before_512), "above_512_final_rows": segment(&samples_after_512),
            "measured_ns": measured_ns.to_string(), "elapsed_including_warmup_ns": measured_start.elapsed().as_nanos().to_string(),
            "transactions_per_second": sample_count.to_f64().expect("sample count fits f64") / (measured_ns.to_f64().expect("duration fits f64") / 1e9), "errors": 0,
            "verified_row_count": actual_rows, "verified_checkpoint": actual_checkpoint,
            "raw_samples_ns": samples.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "exchange_samples_ns": phases.iter().map(|p| p.map(|n| n.to_string())).collect::<Vec<_>>(),
            "native_before": before, "native_after": after, "runtime_before": runtime_before, "runtime_after": runtime_after,
            "counter_scope": "engine-wide native durability counters include background work; no caller-thread commit attribution"
        })
    );
    drop(insert);
    drop(checkpoint);
    drop(client);
    connection.await??;
    if let Some(handle) = proxy {
        handle.await??;
    }
    if let Some(signal) = shutdown {
        signal.request();
    }
    if let Some(handle) = server {
        handle.await??;
    }
    if let Some(instance) = cassie {
        instance.shutdown();
    }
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

//! Same-host plan cache diagnostic for the manual full Tier 4 owner.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::Cassie;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_postgres::Client;

use super::workloads::pgwire_listener::{PgwireClientConfig, PgwireListener};
use cache::{SerializedL2, Snapshot, Stage};
use fixture::{Case, SEARCH_PATH};
use schedule::{ordered_actions, Action, ACTIONS};

mod cache;
mod fixture;
#[path = "../../support/fixture_dir.rs"]
mod fixture_dir;
mod schedule;

const CYCLES: usize = 15;
const WARMUPS: usize = 3;
const OUTPUT: &str = "tier4-integration-pgwire-plan-cache-1871.json";

/// Attach after the regular owner measurements. Nothing runs on scheduled jobs.
pub(super) fn run_if_selected() {
    if !cfg!(all(target_os = "linux", target_arch = "aarch64"))
        || std::env::var("GITHUB_WORKFLOW").as_deref() != Ok("Bench Integration")
        || std::env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch")
        || std::env::var("BENCH_PROFILE").as_deref() != Ok("full")
        || std::env::var("BENCH_OWNER").as_deref() != Ok("tier4_integration_pgwire")
    {
        return;
    }

    let path = std::env::temp_dir().join(format!("cassie-plan-cache-{}", uuid::Uuid::new_v4()));
    let _cleanup = fixture_dir::FixtureDir::new(path.clone());
    let mut config = CassieRuntimeConfig {
        password: uuid::Uuid::new_v4().to_string(),
        ..CassieRuntimeConfig::default()
    };
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Arc::new(
        Cassie::new_local_with_data_dir_and_config(&path, config.clone())
            .expect("open local plan-cache fixture"),
    );
    cassie.startup().expect("start plan-cache fixture");
    let cases = fixture::seed(&cassie);
    let runtime = super::workloads::runtime();
    let evidence = runtime.block_on(run(&cassie, &config, &cases));
    cassie.shutdown();

    write_receipt(&json!({
        "issue": 1871,
        "source": std::env::var("GITHUB_SHA").expect("source commit"),
        "run_id": std::env::var("CASSIE_BENCH_RUN_ID").expect("benchmark run identity"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "protocol": "stock tokio-postgres Simple Query on two authenticated loopback connections",
        "storage": "local Midge",
        "execution_result_cache": "disabled",
        "plan_cache_entries_limit": config.limits.plan_cache_entries,
        "query_memory_budget_bytes": config.limits.query_memory_budget_bytes,
        "l2_plan_ttl_seconds": config.limits.cf2_plan_ttl_seconds,
        "fixture": {"seed": 42, "scale": 1, "sha256": fixture::sha256()},
        "cycles_per_action_and_query": CYCLES,
        "warmup_reads_per_action": WARMUPS,
        "timed_reads_per_action": 3,
        "l1_entries": "resident entry count; deep retained L1 bytes unavailable",
        "l2_footprint": "visible serialized plan key/value bytes in Temp; excludes native storage overhead",
        "evidence": evidence,
    }));
}

async fn run(cassie: &Arc<Cassie>, config: &CassieRuntimeConfig, cases: &[Case; 2]) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind pgwire");
    let (mut server, reader, reader_task) =
        PgwireListener::start(listener, Arc::clone(cassie), config)
            .await
            .expect("start local pgwire");
    let (writer, writer_task) = PgwireClientConfig::new(server.port(), config)
        .connect()
        .await
        .expect("connect separate projector");
    for client in [&reader, &writer] {
        client
            .batch_execute(SEARCH_PATH)
            .await
            .expect("set RBAC search path");
    }

    let footprint_before = SerializedL2::read(cassie);
    let mut cold = Vec::new();
    for case in cases {
        cold.push(cold_witness(cassie, &reader, case).await);
    }
    let footprint_after_cold = SerializedL2::read(cassie);
    let mut runs = Vec::new();
    let mut committed = Vec::new();
    let mut next_event = 0;
    for case in cases {
        let trials = measure(
            cassie,
            (&reader, &writer),
            case,
            &mut next_event,
            &mut committed,
        )
        .await;
        runs.push(json!({
            "query": case.name,
            "expected_rows": case.expected_rows(),
            "summary": summarize(&trials),
            "trials": trials,
        }));
    }
    let footprint_after_measurement = SerializedL2::read(cassie);
    assert_eq!(
        fixture::wire_rows(
            &writer
                .simple_query("SELECT id, state FROM projection_events ORDER BY id")
                .await
                .expect("read projector rows")
        ),
        committed
            .iter()
            .map(|id| vec![Some(id.to_string()), Some("active".to_owned())])
            .collect::<Vec<_>>()
    );

    drop((reader, writer));
    reader_task.await.expect("join reader");
    writer_task.await.expect("join projector");
    server.shutdown().await.expect("stop local pgwire");
    json!({
        "cold_sanity": cold,
        "serialized_l2_before": footprint_before,
        "serialized_l2_after_cold_sanity": footprint_after_cold,
        "serialized_l2_after_measurement": footprint_after_measurement,
        "verified_committed_event_ids": committed,
        "runs": runs,
    })
}

async fn checked_read(client: &Client, case: &Case) {
    case.verify(
        &client
            .simple_query(&case.sql)
            .await
            .expect("checked RBAC request"),
    );
}

async fn checked_cache_read(cassie: &Cassie, reader: &Client, case: &Case) -> Stage {
    let before = Snapshot::read(cassie);
    checked_read(reader, case).await;
    Stage::finish(cassie, before)
}

async fn cold_witness(cassie: &Cassie, reader: &Client, case: &Case) -> Value {
    let first = checked_cache_read(cassie, reader, case).await;
    let second = checked_cache_read(cassie, reader, case).await;
    assert_eq!(first.delta.compiles, 1, "{} cold compile", case.name);
    assert_eq!(
        second.delta.promotions, 1,
        "{} second-read promotion",
        case.name
    );
    cassie.runtime().invalidate_plan_cache();
    let restored = checked_cache_read(cassie, reader, case).await;
    assert_eq!(restored.before.l1_entries, 0);
    assert_eq!(restored.delta.l2_hits, 1, "{} cold L1 read", case.name);
    assert_eq!(restored.delta.compiles, 0);
    json!({
        "query": case.name, "first_compile": first, "second_promotion": second,
        "after_explicit_l1_clear": restored,
    })
}

#[derive(Serialize)]
struct Read {
    elapsed_ns: u128,
    cache: Stage,
}

#[derive(Serialize)]
struct Trial {
    cycle: usize,
    action: Action,
    event_id: u64,
    writer_elapsed_ns: Option<u128>,
    writer_data_epoch_before: u64,
    writer_data_epoch_after: u64,
    reads: [Read; 3],
}

async fn timed_read(cassie: &Cassie, reader: &Client, case: &Case) -> Read {
    let before = Snapshot::read(cassie);
    let start = Instant::now();
    let messages = reader
        .simple_query(&case.sql)
        .await
        .expect("timed RBAC request");
    let elapsed_ns = start.elapsed().as_nanos();
    case.verify(&messages);
    Read {
        elapsed_ns,
        cache: Stage::finish(cassie, before),
    }
}

async fn measure(
    cassie: &Cassie,
    (reader, writer): (&Client, &Client),
    case: &Case,
    event: &mut u64,
    committed: &mut Vec<u64>,
) -> Vec<Trial> {
    let mut trials = Vec::with_capacity(CYCLES * ACTIONS.len());
    for cycle in 0..CYCLES {
        for action in ordered_actions(cycle) {
            for _ in 0..WARMUPS {
                checked_read(reader, case).await;
            }
            *event += 1;
            let writer_data_epoch_before = cassie.runtime().data_epoch();
            let writer_elapsed_ns = writer_action(writer, action, *event).await;
            let writer_data_epoch_after = cassie.runtime().data_epoch();
            if action == Action::Commit {
                committed.push(*event);
            }
            let reads = [
                timed_read(cassie, reader, case).await,
                timed_read(cassie, reader, case).await,
                timed_read(cassie, reader, case).await,
            ];
            trials.push(Trial {
                cycle: cycle + 1,
                action,
                event_id: *event,
                writer_elapsed_ns,
                writer_data_epoch_before,
                writer_data_epoch_after,
                reads,
            });
        }
    }
    trials
}

async fn writer_action(writer: &Client, action: Action, event_id: u64) -> Option<u128> {
    let end = match action {
        Action::Idle => return None,
        Action::Commit => "COMMIT",
        Action::Rollback => "ROLLBACK",
    };
    let start = Instant::now();
    writer
        .batch_execute("BEGIN")
        .await
        .expect("begin projector action");
    writer
        .batch_execute(&format!(
            "INSERT INTO projection_events VALUES ({event_id}, 'active')"
        ))
        .await
        .expect("stage projector event");
    writer
        .batch_execute(end)
        .await
        .expect("finish projector action");
    Some(start.elapsed().as_nanos())
}

fn percentiles(mut samples: Vec<u128>) -> Value {
    samples.sort_unstable();
    let count = samples.len();
    let middle = count / 2;
    let p50 = if count.is_multiple_of(2) {
        samples[middle - 1] + (samples[middle] - samples[middle - 1]) / 2
    } else {
        samples[middle]
    };
    json!({"samples": count, "p50_ns": p50, "p95_ns": samples[(count * 95).div_ceil(100) - 1]})
}

fn summarize(trials: &[Trial]) -> [Value; 3] {
    ACTIONS.map(|action| {
        let matching = trials.iter().filter(|trial| trial.action == action);
        let first = matching
            .clone()
            .map(|trial| trial.reads[0].elapsed_ns)
            .collect();
        let steady = matching
            .flat_map(|trial| [trial.reads[1].elapsed_ns, trial.reads[2].elapsed_ns])
            .collect();
        json!({"action": action, "first": percentiles(first), "steady": percentiles(steady)})
    })
}

fn write_receipt(receipt: &Value) {
    let directory = std::env::var_os("STRESS_OUTPUT_DIR")
        .map_or_else(|| PathBuf::from("target/stress"), PathBuf::from);
    std::fs::create_dir_all(&directory).expect("create plan-cache receipt directory");
    let bytes = serde_json::to_vec_pretty(receipt).expect("encode plan-cache receipt");
    std::fs::write(directory.join(OUTPUT), bytes).expect("write plan-cache receipt");
}

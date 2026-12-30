//! Closed-loop concurrent pgwire projector control with clean-restart replay.
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::Barrier;
use tokio::task::JoinSet;

#[path = "tier4_projection_sustained/client.rs"]
mod client;
#[path = "tier4_projection_sustained/fixture.rs"]
mod fixture;
#[path = "tier4_projection_sustained/remote.rs"]
mod remote;
#[path = "tier4_projection_sustained/verification.rs"]
mod verification;

fn sustained_settings() -> Result<(usize, u64), Box<dyn std::error::Error>> {
    let clients: usize = std::env::var("CASSIE_SUSTAINED_CLIENTS")
        .unwrap_or_else(|_| "1".to_owned())
        .parse()?;
    if ![1, 4, 16].contains(&clients) {
        return Err(std::io::Error::other("clients must be 1, 4, or 16").into());
    }
    let seconds: u64 = std::env::var("CASSIE_SUSTAINED_SECONDS")
        .unwrap_or_else(|_| "30".to_owned())
        .parse()?;
    if seconds == 0 || seconds > 600 {
        return Err(std::io::Error::other("seconds must be in 1..=600").into());
    }
    Ok((clients, seconds))
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (clients, seconds) = sustained_settings()?;
    let source =
        std::env::var("CASSIE_SUSTAINED_SOURCE").expect("set exact source and build identity");
    let remote = remote::Remote::load()?;
    if let Some(remote) = &remote {
        if let Some(report) = &remote.verify_from {
            return remote.verify_reopen(&source, clients, report).await;
        }
    }
    let path = std::env::temp_dir().join(format!("cassie-sustained-{}", uuid::Uuid::new_v4()));
    let instance = if let Some(remote) = &remote {
        fixture::Fixture::remote(remote.address)
    } else {
        fixture::Fixture::open(&path).await?
    };
    let storage_path = remote.is_none().then_some(&path);
    let server_source = remote.as_ref().map(|remote| &remote.source);
    let (admin, admin_connection) = instance.connect().await?;
    admin.batch_execute("CREATE TABLE sustained_projection_rows (owner BIGINT, seq BIGINT, payload TEXT, PRIMARY KEY (owner, seq))").await?;
    admin.batch_execute("CREATE TABLE sustained_projection_checkpoint (owner BIGINT PRIMARY KEY, position BIGINT)").await?;
    for owner in 0..clients {
        admin
            .batch_execute(&format!(
                "INSERT INTO sustained_projection_checkpoint (owner, position) VALUES ({owner}, 0)"
            ))
            .await?;
    }
    let barrier = Arc::new(Barrier::new(clients + 1));
    let mut workers = JoinSet::new();
    for owner in 0..clients {
        let (client, connection) = instance.connect().await?;
        let writer = client::Writer::prepare(i64::try_from(owner)?, client, connection).await?;
        let barrier = Arc::clone(&barrier);
        workers.spawn(async move { writer.run(barrier, Duration::from_secs(seconds)).await });
    }
    let started = Instant::now();
    barrier.wait().await;
    let mut reports = Vec::with_capacity(clients);
    let mut join_errors = Vec::new();
    while let Some(report) = workers.join_next().await {
        match report {
            Ok(report) => reports.push(report),
            Err(error) => join_errors.push(format!("{error:?}")),
        }
    }
    let elapsed = started.elapsed();
    reports.sort_by_key(|report| report.owner);
    // Preserve acknowledged work even if a later verification or restart fails.
    println!(
        "{}",
        json!({
            "record": "measurement", "status": "pending_verification", "source": source,
            "storage_path": storage_path, "server_source": server_source, "clients": clients,
            "elapsed_ns_including_start_barrier_and_drain": elapsed.as_nanos().to_string(),
            "client_reports": reports, "join_errors": join_errors
        })
    );
    let initial_progress = verification::progress(&admin, &reports).await?;
    drop(admin);
    admin_connection.await??;
    instance.close().await?;
    let eligible = join_errors.is_empty()
        && reports.len() == clients
        && reports.iter().all(|report| report.error.is_none())
        && initial_progress.iter().all(|item| item.matches);
    let recovery = if remote.is_none() {
        Some(verification::reopen(&path, &reports, eligible).await?)
    } else {
        None
    };
    let valid = eligible && recovery.as_ref().is_none_or(verification::Recovery::valid);
    let acknowledged: u64 = reports.iter().map(|report| report.acknowledged).sum();
    let throughput = cassie::types::numeric::u64_to_f64(acknowledged) / elapsed.as_secs_f64();
    println!(
        "{}",
        json!({
            "record": "verification", "source": source, "server_source": server_source,
            "storage": "local", "storage_path": storage_path, "clients": clients,
            "duration_seconds_per_client": seconds, "elapsed_ns_including_start_barrier_and_drain": elapsed.as_nanos().to_string(),
            "closed_loop_acknowledged_per_second_including_start_barrier_and_drain": throughput,
            "acknowledged": acknowledged, "valid": valid, "client_reports": reports, "join_errors": join_errors,
            "initial_progress": initial_progress,
            "recovered_progress": recovery.as_ref().map(|recovery| &recovery.progress),
            "replayed_next_event": recovery.as_ref().and_then(|recovery| recovery.replayed.as_ref()),
            "recovery_boundary": if remote.is_some() { "live readback; reopen requires a separate verification run" } else { "clean shutdown and reopen; next deterministic event replayed from each recovered checkpoint; not a crash test" },
            "workload": "one connection and checkpoint row per client; each transaction writes one owner/sequence row and advances that owner's checkpoint",
            "start_scope": "barrier releases prepared clients together; it does not prove their transactions overlapped",
            "sample_retention": "first 20,000 successful latencies per client; samples_dropped records later successes; a truncated subset can be biased and must not be reported as the full-run distribution",
            "failure_evidence_scope": "client reports are emitted after all workers join; a whole-run timeout can lose in-flight samples and completed but not-yet-emitted reports; task panic can lose its in-flight samples",
            "hang_guards": "60 seconds per transaction, 5 seconds for rollback/connection shutdown, whole-run duration plus 300 seconds"
        })
    );
    if !valid {
        return Err(std::io::Error::other("sustained projection verification failed").into());
    }
    Ok(())
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let seconds = std::env::var("CASSIE_SUSTAINED_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30)
        .min(600);
    let guard = Duration::from_secs(seconds + 300);
    match runtime.block_on(async { tokio::time::timeout(guard, run()).await }) {
        Ok(Ok(())) => (),
        Ok(Err(error)) => {
            eprintln!("sustained projection benchmark failed: {error:?}");
            std::process::exit(1);
        }
        Err(_) => {
            println!(
                "{}",
                json!({"record": "failure", "status": "invalid", "stage": "whole_run_hang_guard", "source": std::env::var("CASSIE_SUSTAINED_SOURCE").ok(), "in_flight_samples_and_completed_unemitted_reports_may_be_lost": true})
            );
            eprintln!("sustained projection benchmark whole-run hang guard expired");
            std::process::exit(1);
        }
    }
}

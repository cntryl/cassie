use std::time::Instant;

use cassie::app::Cassie;
use cassie::runtime::AdmissionCaptureSamples;
use serde::Serialize;
use serde_json::{json, Value};

use super::{
    boundary, run_arm, write_receipt, ClientSamples, Connection, CALIBRATION_ARMS, CLIENTS,
    RECEIPT_FILE, REQUESTS_PER_CLIENT,
};

const OBSERVED_RECEIPT: &str = "tier4-integration-pgwire-mixed-admission-observed-aa.json";

pub(super) fn manual_full() -> bool {
    std::env::var("GITHUB_WORKFLOW").as_deref() == Ok("Bench Integration")
        && std::env::var("GITHUB_EVENT_NAME").as_deref() == Ok("workflow_dispatch")
        && std::env::var("BENCH_PROFILE").as_deref() == Ok("full")
        && std::env::var("BENCH_OWNER").as_deref() == Ok("tier4_integration_pgwire")
}

pub(super) async fn run(cassie: &Cassie, clients: &[Connection]) {
    let mut pids = [0_i32; CLIENTS];
    for (pid, (client, _)) in pids.iter_mut().zip(clients) {
        *pid = client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .expect("read mixed admission backend PID")
            .get(0);
    }

    let mut arms = Vec::with_capacity(CALIBRATION_ARMS * 2);
    for pair in 1..=CALIBRATION_ARMS {
        let first_observed = pair % 2 == 0;
        for observe in [first_observed, !first_observed] {
            let arm = run_arm_with_receipt(cassie, clients, pids, pair, observe).await;
            let failed = arm.error.is_some();
            arms.push(arm);
            if failed {
                write_observed_receipt(pids, &arms, "incomplete");
                panic!("mixed admission observation incomplete; see {OBSERVED_RECEIPT}");
            }
        }
    }
    write_observed_receipt(pids, &arms, "complete");
}

fn write_observed_receipt(pids: [i32; CLIENTS], arms: &[Arm], status: &str) {
    write_receipt(
        OBSERVED_RECEIPT,
        &json!({
            "scenario_id": "perf.pgwire.mixed_admission.10k-mixed",
            "source_sha": std::env::var("GITHUB_SHA").ok(),
            "run_id": std::env::var("CASSIE_BENCH_RUN_ID").ok(),
            "status": status,
            "wake_policy": "ordinary",
            "arm_design": "same-build observer-off/on pairs, alternating order, same warmed connections",
            "fixture_and_queries_receipt": RECEIPT_FILE,
            "clients_by_backend_pid": pids,
            "requests_per_client_per_arm": REQUESTS_PER_CLIENT,
            "admission_wait_ns": "first failed worker acquisition through the last interruption check; zero for an immediate permit",
            "admission_rewaits": "notified retries that still found no free worker",
            "worker_inclusive_ns": "engine SQL execution on the worker, including observed feedback acquisition and local cleanup",
            "feedback_acquire_ns": "lock acquisition time inside that worker, with acquisition counts per lock",
            "arms": arms,
        }),
    );
}

#[derive(Serialize)]
struct Arm {
    pair: usize,
    observer_enabled: bool,
    elapsed_ns: u128,
    clients: Vec<ClientSamples>,
    boundary_before: Boundary,
    boundary_after: Boundary,
    capture: Option<AdmissionCaptureSamples>,
    error: Option<&'static str>,
}

async fn run_arm_with_receipt(
    cassie: &Cassie,
    clients: &[Connection],
    pids: [i32; CLIENTS],
    pair: usize,
    observer_enabled: bool,
) -> Arm {
    let boundary_before = Boundary::read(cassie);
    let observation = observer_enabled
        .then(|| cassie.runtime().capture_pgwire_admission(pids))
        .transpose();
    let start = Instant::now();
    let samples = run_arm(clients).await;
    let elapsed_ns = start.elapsed().as_nanos();
    let capture = observation.and_then(|active| {
        active
            .map(cassie::runtime::AdmissionCapture::finish)
            .transpose()
    });
    let boundary_after = Boundary::read(cassie);
    let error = match &capture {
        Err(reason) => Some(*reason),
        Ok(Some(recorded)) if !covered(recorded, pids) => Some("incomplete per-request capture"),
        _ if !boundary_before.released() || !boundary_after.released() => {
            Some("query capacity still held at an arm boundary")
        }
        _ => None,
    };
    Arm {
        pair,
        observer_enabled,
        elapsed_ns,
        clients: samples,
        boundary_before,
        boundary_after,
        capture: capture.ok().flatten(),
        error,
    }
}

fn covered(receipt: &AdmissionCaptureSamples, pids: [i32; CLIENTS]) -> bool {
    !receipt.overflowed
        && receipt.backends.iter().zip(pids).all(|(backend, pid)| {
            backend.backend_pid == pid
                && backend.requests.len() == REQUESTS_PER_CLIENT
                && backend.requests.iter().enumerate().all(|(index, request)| {
                    request.ordinal == index + 1
                        && request.admission.is_some()
                        && request.worker.is_some()
                })
        })
}

#[derive(Serialize)]
struct Boundary {
    query_worker_permits: u64,
    queued_statements: usize,
    metrics: Value,
}

impl Boundary {
    fn read(cassie: &Cassie) -> Self {
        Self {
            query_worker_permits: cassie.runtime().current_query_worker_permits(),
            queued_statements: cassie.runtime().queued_statement_count(),
            metrics: boundary(cassie),
        }
    }

    fn released(&self) -> bool {
        self.query_worker_permits == 0
            && self.queued_statements == 0
            && self.metrics["runtime"]["running_queries"].as_u64() == Some(0)
            && self.metrics["runtime"]["active_operator_workers"].as_u64() == Some(0)
    }
}

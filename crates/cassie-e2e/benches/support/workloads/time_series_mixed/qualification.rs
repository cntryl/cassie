use std::path::{Path, PathBuf};

use cntryl_stress::StressRunner;
use serde::Serialize;

use super::{
    artifacts::{qualification_dispatch, QualificationRoute},
    correctness_failures, open_timing_criteria, run_scenario_spec, stress_runner, HostProfile,
    RunKind, ScenarioInput, CARDINALITIES, QUERY_BUDGET_BYTES, SCALES,
};

pub(super) fn run(host: &HostProfile, directory: &Path) {
    assert_eq!(
        super::model::time_scale_percent(),
        100,
        "qualification requires the full timeline"
    );
    std::fs::create_dir_all(directory).expect("create #1350 qualification evidence directory");
    let mut runner = stress_runner(host, Some(directory));
    let mut receipt = Receipt {
        status: "running",
        source_revision: std::env::var("GITHUB_SHA").ok(),
        run_id: std::env::var("CASSIE_BENCH_RUN_ID").ok(),
        runner_image: std::env::var("ImageOS").ok(),
        runner_image_version: std::env::var("ImageVersion").ok(),
        deployment_profile: &host.profile_id,
        query_memory_budget_bytes: QUERY_BUDGET_BYTES,
        expected_cells: SCALES.len() * CARDINALITIES.len(),
        reported_phases: Vec::new(),
        stop: None,
    };
    receipt.write(directory);
    // The registered order starts with the 100k/16 pilot. Stop before the
    // next cell if the current cell cannot establish its operating point.
    'matrix: for (events, scale) in SCALES {
        for devices in CARDINALITIES {
            if let Err(stop) = run_cell(
                &mut runner,
                host,
                directory,
                events,
                scale,
                devices,
                &mut receipt,
            ) {
                receipt.status = if stop.failed { "failed" } else { "stopped" };
                receipt.stop = Some(stop);
                receipt.write(directory);
                break 'matrix;
            }
        }
    }
    let _run = runner.finish();
    if let Some(stop) = &receipt.stop {
        assert!(
            !stop.failed,
            "#1350 qualification evidence failed in {}: {:?}",
            stop.phase, stop.reasons
        );
        eprintln!(
            "#1350 qualification stopped in {}: {:?}",
            stop.phase, stop.reasons
        );
    } else {
        receipt.status = "complete";
        receipt.write(directory);
    }
}

pub(super) fn selected_campaign() -> Option<(QualificationRoute, PathBuf)> {
    if !std::env::var("GITHUB_EVENT_NAME").is_ok_and(|value| value == "workflow_dispatch")
        || !std::env::var("GITHUB_WORKFLOW").is_ok_and(|value| value == "Bench Product")
        || !std::env::var("GITHUB_REF").is_ok_and(|value| value == "refs/heads/main")
        || !std::env::var("CASSIE_BENCH_PRODUCT_PROFILE").is_ok_and(|value| value == "full")
    {
        return None;
    }
    let path = std::env::var_os("GITHUB_EVENT_PATH").expect("workflow dispatch event path");
    let event = std::fs::File::open(path).expect("open workflow dispatch event");
    let event = serde_json::from_reader(event).expect("read workflow dispatch inputs");
    let route = qualification_dispatch(&event)?;
    let output = std::env::var_os("CASSIE_BENCH_PRODUCT_OUTPUT_DIR")
        .expect("time-series product evidence directory");
    Some((route, PathBuf::from(output).join("qualification-1350")))
}

#[derive(Serialize)]
struct Receipt<'a> {
    status: &'static str,
    source_revision: Option<String>,
    run_id: Option<String>,
    runner_image: Option<String>,
    runner_image_version: Option<String>,
    deployment_profile: &'a str,
    query_memory_budget_bytes: usize,
    expected_cells: usize,
    reported_phases: Vec<String>,
    stop: Option<Stop>,
}

impl Receipt<'_> {
    fn write(&self, directory: &Path) {
        let bytes = serde_json::to_vec_pretty(self).expect("serialize #1350 qualification receipt");
        let temporary = directory.join("qualification.json.tmp");
        std::fs::write(&temporary, bytes).expect("write #1350 qualification receipt");
        std::fs::rename(temporary, directory.join("qualification.json"))
            .expect("publish #1350 qualification receipt");
    }
}

#[derive(Serialize)]
struct Stop {
    phase: String,
    failed: bool,
    reasons: Vec<String>,
}

impl Stop {
    fn failed(phase: String, reason: String) -> Self {
        Self {
            phase,
            failed: true,
            reasons: vec![reason],
        }
    }

    fn unmeasured(phase: String, reason: &str) -> Self {
        Self {
            phase,
            failed: false,
            reasons: vec![reason.to_owned()],
        }
    }
}

fn run_cell(
    runner: &mut StressRunner,
    host: &HostProfile,
    directory: &Path,
    event_count: usize,
    scale: &str,
    device_count: usize,
    receipt: &mut Receipt<'_>,
) -> Result<(), Stop> {
    let mut sustainable_rate = None;
    let mut reader_baseline_p95 = None;
    for kind in RunKind::ALL {
        let phase = format!("{}.{scale}.{device_count}devices", kind.slug());
        let report = match run_scenario_spec(
            runner,
            host,
            ScenarioInput {
                scale,
                event_count,
                device_count,
                kind,
                sustainable_rate,
                reader_baseline_p95,
                qualification_directory: Some(directory),
            },
        ) {
            Ok(Some(report)) => report,
            Ok(None) => {
                return Err(Stop::failed(
                    phase,
                    "scenario produced no raw report".to_owned(),
                ))
            }
            Err(path) => {
                return Err(Stop::failed(
                    phase,
                    format!(
                        "scheduled retention reached its request deadline; failed evidence: {}",
                        path.display()
                    ),
                ))
            }
        };
        receipt.reported_phases.push(phase.clone());
        receipt.write(directory);
        let has_baseline = match kind {
            RunKind::IngestOnly => report.sustainable_rate > 0,
            RunKind::ReaderOnly => report.reader_p95_us.is_finite() && report.reader_p95_us > 0.0,
            RunKind::Mixed => true,
        };
        // The ingest worker does not open a measurement window when the
        // bracket is zero. Still check every available oracle in that case.
        let mut failures = correctness_failures(&phase, kind, &report, has_baseline);
        if matches!(kind, RunKind::Mixed)
            && (report.oracle_checkpoints.is_empty()
                || report.reopened_page_checks == 0
                || report.maintenance.rollup_debt)
        {
            failures.push(
                "mixed phase requires checkpoint probes, reopened pages and a debt-free rollup"
                    .to_owned(),
            );
        }
        if !failures.is_empty() {
            return Err(Stop {
                phase,
                failed: true,
                reasons: failures,
            });
        }

        match kind {
            RunKind::IngestOnly if has_baseline => {
                sustainable_rate = Some(report.sustainable_rate);
            }
            RunKind::ReaderOnly if has_baseline => {
                reader_baseline_p95 = Some(report.reader_p95_us);
            }
            RunKind::IngestOnly => {
                return Err(Stop::unmeasured(
                    phase,
                    "no sustainable ingest rate was measured",
                ));
            }
            RunKind::ReaderOnly => {
                return Err(Stop::unmeasured(
                    phase,
                    "no positive reader-only p95 was measured",
                ));
            }
            RunKind::Mixed => {
                let mut reasons = open_timing_criteria(&phase, kind, reader_baseline_p95, &report);
                if report.elapsed < kind.duration()
                    || report
                        .mixed_to_reader_p95_ratio
                        .is_none_or(|ratio| !ratio.is_finite() || ratio <= 0.0)
                {
                    reasons.push(
                        "the ten-minute window or the mixed reader p95 was incomplete".to_owned(),
                    );
                }
                if !reasons.is_empty() {
                    return Err(Stop {
                        phase,
                        failed: false,
                        reasons,
                    });
                }
            }
        }
    }
    Ok(())
}

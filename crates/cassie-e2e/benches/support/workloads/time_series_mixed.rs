//! Native-disk mixed projector, prepared range reader, and maintenance campaign.

#[path = "time_series_mixed/artifacts.rs"]
mod artifacts;
#[path = "time_series_mixed/evidence.rs"]
mod evidence;
#[path = "time_series_mixed/fixture.rs"]
mod fixture;
#[path = "time_series_mixed/model.rs"]
mod model;
#[path = "time_series_mixed/qualification.rs"]
mod qualification;
#[path = "time_series_mixed/workers.rs"]
mod workers;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cntryl_stress::artifact::{BenchmarkMode, BenchmarkSpec, MeasurementIntent};
use cntryl_stress::{
    LogicalUnit, OperationOutcome, StressContext, StressRunner, StressRunnerConfig,
};

use self::evidence::HostProfile;
use self::fixture::Fixture;

const OWNER: &str = "tier5_time_series_mixed";
const SCALES: [(usize, &str); 2] = [(100_000, "100k"), (250_000, "250k")];
const CARDINALITIES: [usize; 2] = [16, 1_024];
const QUERY_BUDGET_BYTES: usize = fixture::QUERY_MEMORY_BUDGET_BYTES;

#[derive(Clone, Copy)]
enum RunKind {
    IngestOnly,
    ReaderOnly,
    Mixed,
}

impl RunKind {
    const ALL: [Self; 3] = [Self::IngestOnly, Self::ReaderOnly, Self::Mixed];

    const fn slug(self) -> &'static str {
        match self {
            Self::IngestOnly => "ingest_only",
            Self::ReaderOnly => "reader_only",
            Self::Mixed => "mixed",
        }
    }

    fn duration(self) -> Duration {
        match self {
            Self::IngestOnly => model::scaled(model::INGEST_SECONDS),
            Self::ReaderOnly => model::scaled(model::READER_SECONDS),
            Self::Mixed => model::scaled(model::MIXED_SECONDS),
        }
    }
}

fn pinned_mixed_rate() -> Option<u64> {
    if std::env::var_os("CASSIE_BENCH_PRODUCT_PROFILE").is_some() {
        return Some(2_000);
    }
    std::env::var("CASSIE_BENCH_TS_MIXED_SMOKE_MIXED_ONLY_RATE")
        .ok()
        .and_then(|rate| rate.parse().ok())
}

fn selected_cardinalities() -> &'static [usize] {
    if std::env::var("STRESS_PROFILE").is_ok_and(|profile| profile == "smoke")
        || std::env::var_os("CASSIE_BENCH_PRODUCT_PROFILE").is_some()
    {
        &[16]
    } else {
        &CARDINALITIES
    }
}

pub fn run() {
    let host = HostProfile::capture_and_require();
    let qualification = qualification::selected_campaign();
    if let Some((artifacts::QualificationRoute::Direct, directory)) = &qualification {
        qualification::run(&host, directory);
        return;
    }
    let mut runner = stress_runner(&host, None);
    let mut completed_scenarios = 0;
    let mut expected_scenarios = 0;
    let mut failures = Vec::new();
    let only = std::env::var("CASSIE_BENCH_TS_MIXED_ONLY").ok();
    let mut open_timing = Vec::new();

    let cardinalities = selected_cardinalities();
    for (event_count, scale) in scales() {
        for &device_count in cardinalities {
            // Smoke runs may select one combination as `<scale>:<devices>`;
            // the qualification run leaves the filter unset.
            if only
                .as_deref()
                .is_some_and(|only| only != format!("{scale}:{device_count}"))
            {
                continue;
            }
            let mut sustainable_rate = None;
            let mut reader_baseline_p95 = None;
            // Harness smoke runs may pin the ingest-only point and run only the
            // mixed scenario; qualification runs never set this variable.
            let smoke_mixed_rate = pinned_mixed_rate();
            if smoke_mixed_rate.is_some() {
                sustainable_rate = smoke_mixed_rate;
            }
            for kind in RunKind::ALL {
                if smoke_mixed_rate.is_some() && !matches!(kind, RunKind::Mixed) {
                    continue;
                }
                if std::env::var("CASSIE_BENCH_TS_MIXED_SMOKE_KIND")
                    .is_ok_and(|only_kind| only_kind != kind.slug())
                {
                    continue;
                }
                if matches!(kind, RunKind::Mixed) && smoke_mixed_rate.is_none() {
                    assert!(
                        reader_baseline_p95.is_some_and(|p95| p95 > 0.0),
                        "mixed profile requires a measured reader-only p95 baseline"
                    );
                }
                let report = match run_scenario_spec(
                    &mut runner,
                    &host,
                    ScenarioInput {
                        scale,
                        event_count,
                        device_count,
                        kind,
                        sustainable_rate,
                        reader_baseline_p95,
                        qualification_directory: None,
                    },
                ) {
                    Ok(report) => report,
                    Err(path) => {
                        let _run = runner.finish();
                        panic!(
                            "scheduled retention reached its request deadline; failed evidence: {}",
                            path.display()
                        );
                    }
                };
                expected_scenarios += 1;
                if let Some(report) = report {
                    completed_scenarios += 1;
                    let label = format!("{}.{scale}.{device_count}devices", kind.slug());
                    failures.extend(correctness_failures(&label, kind, &report, true));
                    open_timing.extend(open_timing_criteria(
                        &label,
                        kind,
                        reader_baseline_p95,
                        &report,
                    ));
                    match kind {
                        RunKind::IngestOnly => sustainable_rate = Some(report.sustainable_rate),
                        RunKind::ReaderOnly => reader_baseline_p95 = Some(report.reader_p95_us),
                        RunKind::Mixed => {}
                    }
                }
            }
        }
    }

    let _run = runner.finish();
    report_verdict(
        expected_scenarios,
        completed_scenarios,
        &failures,
        &open_timing,
    );
    if let Some((artifacts::QualificationRoute::AfterProduct, directory)) = qualification {
        qualification::run(&host, &directory);
    }
}

fn report_verdict(
    expected_scenarios: usize,
    completed_scenarios: usize,
    failures: &[String],
    open_timing: &[String],
) {
    assert!(
        expected_scenarios > 0,
        "no mixed workload scenarios matched"
    );
    assert_eq!(
        completed_scenarios, expected_scenarios,
        "the mixed qualification campaign requires every matched scenario"
    );
    for criterion in open_timing {
        eprintln!("open timing criterion (not part of the correctness verdict): {criterion}");
    }
    assert!(
        failures.is_empty(),
        "correctness criteria failed after recording raw evidence: {failures:?}"
    );
    eprintln!(
        "correctness verdict: PASS ({completed_scenarios} scenarios, {} open timing criteria)",
        open_timing.len()
    );
}

/// The qualification matrix. A harness smoke run may replace it with one smaller
/// seed through `CASSIE_BENCH_TS_MIXED_SMOKE_EVENTS`; the qualification run
/// never sets it.
fn scales() -> Vec<(usize, &'static str)> {
    if product_smoke() || std::env::var("STRESS_PROFILE").is_ok_and(|profile| profile == "smoke") {
        return vec![(512, "smoke")];
    }
    if std::env::var_os("CASSIE_BENCH_PRODUCT_PROFILE").is_some() {
        return vec![(100_000, "100k")];
    }
    match std::env::var("CASSIE_BENCH_TS_MIXED_SMOKE_EVENTS")
        .ok()
        .and_then(|events| events.parse::<usize>().ok())
    {
        Some(events) => vec![(events, "smoke")],
        None => SCALES.to_vec(),
    }
}

fn product_smoke() -> bool {
    std::env::var("CASSIE_BENCH_PRODUCT_PROFILE").is_ok_and(|profile| profile == "smoke")
}

fn stress_runner(host: &HostProfile, output_directory: Option<&Path>) -> StressRunner {
    let mut config = StressRunnerConfig::from_env();
    if let Some(directory) = output_directory {
        config.output_dir = directory.to_path_buf();
    }
    config.samples = 1;
    config.warmup_samples = 0;
    config.cooldown_samples = 0;
    let mut metadata = BTreeMap::new();
    metadata.insert("deployment_profile_id".to_owned(), host.profile_id.clone());
    metadata.insert(
        "campaign_contract".to_owned(),
        "time_series_mixed_workload_v1".to_owned(),
    );
    metadata.insert("execution_result_cache".to_owned(), "disabled".to_owned());
    metadata.insert(
        "host_profile_json".to_owned(),
        serde_json::to_string(host).expect("serialize host profile metadata"),
    );
    StressRunner::with_config_and_metadata(OWNER, config, metadata)
}

#[derive(Clone, Copy)]
struct ScenarioInput<'a> {
    scale: &'a str,
    event_count: usize,
    device_count: usize,
    kind: RunKind,
    sustainable_rate: Option<u64>,
    reader_baseline_p95: Option<f64>,
    qualification_directory: Option<&'a Path>,
}

fn run_scenario_spec(
    runner: &mut StressRunner,
    host: &HostProfile,
    input: ScenarioInput<'_>,
) -> Result<Option<workers::ScenarioReport>, PathBuf> {
    let spec = scenario_spec(
        input.scale,
        input.event_count,
        input.device_count,
        input.kind,
    );
    let host = host.clone();
    let output = Arc::new(Mutex::new(None));
    let output_capture = Arc::clone(&output);
    runner.run_spec(&spec, move |context| {
        let fixture = Fixture::seeded(
            input.scale,
            input.event_count,
            input.device_count,
            QUERY_BUDGET_BYTES,
        );
        let (fixture, report) = workers::run_scenario(
            fixture,
            input.kind,
            input.kind.duration(),
            input.sustainable_rate,
            input.reader_baseline_p95,
        );
        let report = match report {
            Ok(report) => {
                record_scenario(context, &host, &fixture, input, &report);
                Ok(report)
            }
            Err(evidence) => {
                let path = evidence::write_retention_deadline(
                    &host,
                    &fixture,
                    &evidence,
                    input.qualification_directory,
                );
                context
                    .metadata("raw_evidence_path", path.display())
                    .metadata("retention_error", "DeadlineExceeded");
                Err(path)
            }
        };
        fixture.cassie.shutdown();
        let failed = report.is_err();
        *output_capture.lock().expect("campaign result mutex") = Some(report);
        if failed {
            Err("scheduled retention: DeadlineExceeded")
        } else {
            Ok(())
        }
    });
    let report = output.lock().expect("campaign result mutex").take();
    report.transpose()
}

fn record_scenario(
    context: &mut StressContext,
    host: &HostProfile,
    fixture: &Fixture,
    input: ScenarioInput<'_>,
    report: &workers::ScenarioReport,
) {
    let raw_path = evidence::write_report(
        host,
        fixture,
        input.kind,
        report,
        input.qualification_directory,
    );
    context
        .metadata("raw_evidence_path", raw_path.display())
        .metadata("offered_events", report.offered_events)
        .metadata("acknowledged_events", report.acknowledged_events)
        .metadata("window_offered_events", report.window_offered_events)
        .metadata(
            "window_acknowledged_events",
            report.window_acknowledged_events,
        )
        .metadata("window_writer_events_per_second", report.writer_rate)
        .metadata("peak_backlog_events", report.peak_backlog_events)
        .metadata("backlog_stable", report.backlog_stable)
        .metadata(
            "sustainable_ingest_events_per_second",
            report.sustainable_rate,
        )
        .metadata(
            "first_unsustainable_rate",
            report
                .first_unsustainable_rate
                .map_or_else(|| "none".to_owned(), |rate| rate.to_string()),
        )
        .metadata("target_writer_events_per_second", report.target_writer_rate)
        .metadata("reader_p50_us", report.reader_p50_us)
        .metadata("reader_p95_us", report.reader_p95_us)
        .metadata("rollup_debt", report.maintenance.rollup_debt)
        .metadata(
            "first_limiting_resource",
            report.first_limiting_resource.clone(),
        )
        .metadata(
            "rollup_refresh_completed",
            report.maintenance.rollup_refresh_completed,
        )
        .metadata("time_series_fallback_scans", report.fallback_scans)
        .metadata("sampled_peak_rss_bytes", report.sampled_peak_rss_bytes)
        .record_external_outcome(
            "campaign_window",
            report.elapsed,
            LogicalUnit::new("event_or_query"),
            OperationOutcome::new(
                report
                    .window_offered_events
                    .saturating_add(report.reader_queries),
                report.completed_operations,
            ),
        );
}

/// Unmet correctness criteria. Every one is an exact count or an exact model
/// comparison, so the verdict is the same on a quiet and on a loaded machine.
/// All raw evidence is written before the campaign fails.
fn correctness_failures(
    label: &str,
    kind: RunKind,
    report: &workers::ScenarioReport,
    require_window_work: bool,
) -> Vec<String> {
    let mut failures = Vec::new();
    let mut require = |condition: bool, message: &str| {
        if !condition {
            failures.push(format!("{label}: {message}"));
        }
    };
    require(
        !require_window_work || report.completed_operations > 0,
        "no work completed in the measured window",
    );
    require(
        report.oracle_mismatches == 0,
        "snapshot and reopened checkpoint, page, relation, rollup and retention oracles must have zero differences",
    );
    require(
        report.correction_events_acknowledged == report.correction_events_expected,
        "the out-of-order correction burst must drain exactly",
    );
    require(
        report.acknowledged_events == report.offered_events,
        "every offered event must be acknowledged",
    );
    require(
        !matches!(kind, RunKind::Mixed) || report.maintenance.rollup_refresh_completed,
        "the rollup refresh must complete",
    );
    require(
        !matches!(kind, RunKind::Mixed)
            || report
                .maintenance_actions
                .iter()
                .any(|action| action.name == "retention_enforcement" && action.completed),
        "scheduled retention must complete",
    );
    require(
        !report.maintenance.pending_retention,
        "the scheduled retention cutoff must not stay pending",
    );
    failures
}

/// Throughput and latency criteria. They depend on the machine's load, so they
/// are recorded with the raw samples and reported here, and stay open until a
/// quiet-machine qualification run decides them.
fn open_timing_criteria(
    label: &str,
    kind: RunKind,
    reader_baseline_p95: Option<f64>,
    report: &workers::ScenarioReport,
) -> Vec<String> {
    let mut open = Vec::new();
    if !report.backlog_stable {
        open.push(format!(
            "{label}: steady ingest backlog was not stable through the window"
        ));
    }
    if matches!(kind, RunKind::IngestOnly) && report.sustainable_rate == 0 {
        open.push(format!(
            "{label}: no sustainable ingest-only rate was found"
        ));
    }
    if let Some(reader_baseline) = reader_baseline_p95 {
        if report.reader_p95_us > reader_baseline * 2.0 {
            open.push(format!(
                "{label}: mixed range-read p95 exceeds twice reader-only p95"
            ));
        }
    }
    open
}

fn scenario_spec(scale: &str, events: usize, devices: usize, kind: RunKind) -> BenchmarkSpec {
    let id = format!(
        "perf.time_series.mixed_workload.{}.{}.{}devices",
        kind.slug(),
        scale,
        devices
    );
    let mut spec = BenchmarkSpec::new(
        id.clone(),
        id,
        5,
        BenchmarkMode::FixedDuration {
            sample_duration: kind.duration(),
        },
    );
    spec.intent = MeasurementIntent::External;
    spec.parameters
        .insert("seed_events".to_owned(), events.to_string());
    spec.parameters
        .insert("device_count".to_owned(), devices.to_string());
    let writer_count = usize::from(matches!(kind, RunKind::IngestOnly | RunKind::Mixed));
    let prepared_readers = if matches!(kind, RunKind::ReaderOnly | RunKind::Mixed) {
        4
    } else {
        0
    };
    let maintenance_workers = usize::from(matches!(kind, RunKind::Mixed));
    spec.parameters
        .insert("writer_count".to_owned(), writer_count.to_string());
    spec.parameters
        .insert("writer_batch_events".to_owned(), "128".to_owned());
    spec.parameters.insert(
        "prepared_reader_count".to_owned(),
        prepared_readers.to_string(),
    );
    spec.parameters.insert(
        "maintenance_worker_count".to_owned(),
        maintenance_workers.to_string(),
    );
    spec.parameters.insert(
        "query_memory_budget_bytes".to_owned(),
        QUERY_BUDGET_BYTES.to_string(),
    );
    spec.metadata.insert(
        "cache_policy".to_owned(),
        "execution_result_cache_disabled".to_owned(),
    );
    spec.metadata
        .insert("workload_mode".to_owned(), kind.slug().to_owned());
    spec.metadata.insert(
        "refresh_at_elapsed_seconds".to_owned(),
        model::scaled_seconds(model::REFRESH_AT_SECONDS).to_string(),
    );
    spec.metadata.insert(
        "correction_at_elapsed_seconds".to_owned(),
        model::scaled_seconds(model::CORRECTION_AT_SECONDS).to_string(),
    );
    spec.metadata.insert(
        "retention_at_elapsed_seconds".to_owned(),
        model::scaled_seconds(model::RETENTION_AT_SECONDS).to_string(),
    );
    spec.metadata.insert(
        "mixed_duration_seconds".to_owned(),
        model::scaled_seconds(model::MIXED_SECONDS).to_string(),
    );
    spec
}

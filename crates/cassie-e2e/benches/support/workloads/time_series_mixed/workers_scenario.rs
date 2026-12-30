use std::time::Duration;

use serde_json::{json, Value};

use super::super::artifacts::RetentionSamples;
use super::{
    current_fallback_scans, reconcile_paced_window, Fixture, RetentionDeadline, RunKind,
    ScenarioOutcome, ScenarioReport, ScenarioRun, SharedMetrics,
};

pub fn run_scenario(
    fixture: Fixture,
    kind: RunKind,
    duration: Duration,
    sustainable_rate: Option<u64>,
    reader_baseline_p95: Option<f64>,
) -> (Fixture, Result<ScenarioReport, Value>) {
    if matches!(kind, RunKind::Mixed) {
        assert!(
            sustainable_rate.is_some_and(|rate| rate > 0),
            "mixed profile requires a nonzero sustainable ingest-only bracket"
        );
    }
    let mut run = ScenarioRun::start(&fixture, kind);
    let mut outcome = run.execute(&fixture, kind, duration, sustainable_rate);
    let elapsed = outcome.measured_elapsed;
    let shutdown_sample_start = run.stop();
    reconcile_paced_window(&mut outcome, &run.shared);
    let fallback_scans =
        current_fallback_scans(&fixture.cassie).saturating_sub(run.fallback_scans_before);
    if let Some(deadline) = outcome.retention_deadline.as_ref() {
        return (
            fixture,
            Err(deadline_evidence(
                &outcome,
                deadline,
                fallback_scans,
                &run.shared,
                shutdown_sample_start,
            )),
        );
    }
    let reopened = fixture.reopen();
    let report = run.report(
        &reopened,
        kind,
        elapsed,
        reader_baseline_p95,
        outcome,
        fallback_scans,
    );
    (reopened, Ok(report))
}

fn deadline_evidence(
    outcome: &ScenarioOutcome,
    deadline: &RetentionDeadline,
    fallback_scans: u64,
    shared: &SharedMetrics,
    shutdown_sample_start: usize,
) -> Value {
    let samples = shared.samples.lock().expect("sample vector mutex");
    let timeline = RetentionSamples {
        samples: samples.as_slice(),
        window_sample_range: outcome.window.sample_range(),
        shutdown_sample_start,
    };
    let before = &outcome.window.before;
    let after = &outcome.window.after;
    json!({
        "retention": deadline,
        "completed_maintenance_actions": outcome.maintenance_actions,
        "oracle_page_checks": outcome.oracle_page_checks,
        "oracle_rows_compared": outcome.oracle_rows_compared,
        "oracle_checkpoints": outcome.oracle_checkpoints,
        "correction_events_expected": outcome.correction_events_expected,
        "correction_events_acknowledged": outcome.correction_events_acknowledged,
        "measured_elapsed_millis": outcome.measured_elapsed.as_millis(),
        "sustainable_ingest_events_per_second": outcome.sustainable_rate,
        "target_writer_events_per_second": outcome.target_writer_rate,
        "writer_counters_at_window_open": [before.scheduled, before.offered, before.acknowledged],
        "writer_counters_at_window_close": [after.scheduled, after.offered, after.acknowledged],
        "writer_counter_order": ["scheduled", "offered", "acknowledged"],
        "time_series_fallback_scans": fallback_scans,
        "sample_timeline": timeline,
    })
}

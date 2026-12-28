//! Bounded, sampling-independent slow statement evidence.

use cassie_runtime::controls::{QueryExecutionControls, StatementPhases, TypedAggregateCounts};
use opentelemetry::metrics::Histogram;
use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::KeyValue;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

use super::finish_span;

#[cfg(test)]
#[path = "slow_statement_tests.rs"]
mod tests;

/// Fixed diagnostic root name used by the trace sampler.
pub const ROOT_NAME: &str = "cassie.pgwire.slow_statement";
static THRESHOLD: OnceLock<Option<Duration>> = OnceLock::new();
static DURATIONS: OnceLock<(Histogram<f64>, Histogram<f64>)> = OnceLock::new();
static CROSSINGS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) use tests::{test_clock, TestReceipt};

fn threshold() -> Option<Duration> {
    #[cfg(test)]
    if let Some((threshold, _)) = tests::policy() {
        return Some(threshold);
    }
    THRESHOLD.get().copied().flatten()
}

/// Installs the server process policy. Absence disables observation.
///
/// # Errors
/// Returns an error for a threshold other than a positive integer in milliseconds.
pub fn configure(value: Option<&str>) -> Result<(), &'static str> {
    let threshold = value.map(parse_threshold).transpose()?;
    let _ = THRESHOLD.set(threshold);
    Ok(())
}

fn parse_threshold(value: &str) -> Result<Duration, &'static str> {
    let millis = value
        .parse::<u64>()
        .ok()
        .filter(|millis| *millis > 0)
        .ok_or("CASSIE_OTEL_SLOW_STATEMENT_MS must be a positive integer")?;
    Ok(Duration::from_millis(millis))
}

/// Installs the shared pgwire completion histogram when metrics export is enabled.
pub fn install_duration_metrics(total: Histogram<f64>, by_operation: Histogram<f64>) {
    let _ = DURATIONS.set((total, by_operation));
}

/// Number of threshold crossings independent of trace sampling.
#[must_use]
pub fn crossings() -> u64 {
    CROSSINGS.load(Ordering::Relaxed)
}

#[derive(Debug, PartialEq, Eq)]
enum Crossing {
    None,
    Event,
    LinkedRoot,
}

fn classification(threshold: Option<Duration>, elapsed: Duration, sampled: bool) -> Crossing {
    if threshold.is_none_or(|threshold| elapsed < threshold) {
        Crossing::None
    } else if sampled {
        Crossing::Event
    } else {
        Crossing::LinkedRoot
    }
}

#[derive(Debug)]
struct StatementElapsed {
    running_since: Option<Instant>,
    active: Duration,
}

impl StatementElapsed {
    fn new(start: Instant) -> Self {
        Self {
            running_since: Some(start),
            active: Duration::ZERO,
        }
    }

    fn stop(&mut self, now: Instant) {
        self.active = self.elapsed(now);
        self.running_since = None;
    }

    fn resume(&mut self, now: Instant) {
        self.running_since = Some(now);
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.active
            + self
                .running_since
                .map_or(Duration::ZERO, |start| now - start)
    }
}

#[derive(Debug)]
pub(crate) struct SlowStatement {
    elapsed: StatementElapsed,
    operation: &'static str,
    status: Option<&'static str>,
    scan: Option<ScanSummary>,
    worker: Option<Duration>,
    query: Option<StatementPhases>,
    parse: Option<Duration>,
    commit: Option<Duration>,
    deferred_commit: Option<Instant>,
}

#[derive(Debug)]
pub(crate) struct ScanSummary {
    path: &'static str,
    storage: &'static str,
    source_rows: i64,
    returned_rows: i64,
    peak_bytes: i64,
    budget_bytes: i64,
    typed: TypedAggregateCounts,
    grouped: TypedAggregateCounts,
    work: Option<cassie_runtime::controls::TypedOperatorWork>,
}

impl ScanSummary {
    pub(crate) fn observed(
        controls: &QueryExecutionControls,
        returned_rows: usize,
    ) -> Option<Self> {
        let reads = controls.statement_work().read_counts();
        let source = reads.source()?;
        Some(Self {
            path: source.path.as_str(),
            storage: source.storage_mode.as_str(),
            source_rows: i64::try_from(source.rows).unwrap_or(i64::MAX),
            returned_rows: i64::try_from(returned_rows).unwrap_or(i64::MAX),
            peak_bytes: i64::try_from(controls.peak_query_memory_bytes()).unwrap_or(i64::MAX),
            budget_bytes: i64::try_from(controls.query_memory_budget_bytes).unwrap_or(i64::MAX),
            typed: reads.typed_aggregate,
            grouped: reads.typed_grouped_aggregate,
            work: reads.typed_work(),
        })
    }

    pub(crate) fn attributes(&self) -> Vec<KeyValue> {
        let mut attributes = vec![
            KeyValue::new("cassie.query.source_path", self.path),
            KeyValue::new("cassie.query.source_storage", self.storage),
            KeyValue::new("cassie.query.source_rows", self.source_rows),
            KeyValue::new("db.response.returned_rows", self.returned_rows),
            KeyValue::new("cassie.query.memory_peak_bytes", self.peak_bytes),
            KeyValue::new("cassie.query.memory_budget_bytes", self.budget_bytes),
        ];
        for (counts, names) in [
            (
                self.typed,
                [
                    "cassie.query.typed_aggregate_attempts",
                    "cassie.query.typed_aggregate_declines",
                    "cassie.query.typed_aggregate_completions",
                ],
            ),
            (
                self.grouped,
                [
                    "cassie.query.typed_grouped_aggregate_attempts",
                    "cassie.query.typed_grouped_aggregate_declines",
                    "cassie.query.typed_grouped_aggregate_completions",
                ],
            ),
        ] {
            if counts.attempts != 0 {
                let values = [counts.attempts, counts.declines, counts.completions];
                for (name, count) in names.into_iter().zip(values) {
                    attributes.push(KeyValue::new(
                        name,
                        i64::try_from(count).unwrap_or(i64::MAX),
                    ));
                }
            }
        }
        if let Some(work) = self.work {
            for (name, count) in [
                ("cassie.query.typed_batches", work.batches),
                ("cassie.query.typed_input_rows", work.input_rows),
                ("cassie.query.typed_selected_rows", work.selected_rows),
                ("cassie.query.typed_output_rows", work.output_rows),
                (
                    "cassie.query.typed_heap_lane_batches",
                    work.heap_lane_batches,
                ),
                ("cassie.query.typed_document_batches", work.document_batches),
                ("cassie.query.typed_column_batches", work.column_batches),
                ("cassie.query.typed_encoded_batches", work.encoded_batches),
                ("cassie.query.typed_replay_batches", work.replay_batches),
            ] {
                attributes.push(KeyValue::new(
                    name,
                    i64::try_from(count).unwrap_or(i64::MAX),
                ));
            }
        }
        attributes
    }
}

impl SlowStatement {
    pub(crate) fn start(operation: &'static str) -> Option<Self> {
        threshold().map(|_| Self {
            elapsed: StatementElapsed::new(Instant::now()),
            operation,
            status: None,
            scan: None,
            worker: None,
            query: None,
            parse: None,
            commit: None,
            deferred_commit: None,
        })
    }

    pub(crate) fn enabled() -> bool {
        threshold().is_some()
    }

    pub(crate) fn record_scan(&mut self, controls: &QueryExecutionControls, returned_rows: usize) {
        self.scan = ScanSummary::observed(controls, returned_rows);
        self.query = controls.statement_work().phases();
        self.parse = controls.statement_work().parse_time();
    }

    pub(crate) fn record_worker(&mut self, worker: Duration, commit: Option<Duration>) {
        self.worker = Some(worker);
        self.commit = commit;
    }

    fn phases(&self) -> impl Iterator<Item = KeyValue> {
        [
            ("cassie.query.parse_ms", self.parse),
            ("cassie.query.bind_ms", self.query.map(|query| query.bind)),
            ("cassie.query.plan_ms", self.query.map(|query| query.plan)),
            (
                "cassie.query.execution_ms",
                self.query.map(|query| query.execution),
            ),
            ("cassie.query.worker_ms", self.worker),
            ("cassie.query.commit_ms", self.commit),
        ]
        .into_iter()
        .filter_map(|(name, duration)| {
            duration.map(|duration| KeyValue::new(name, duration.as_secs_f64() * 1_000.0))
        })
    }

    pub(crate) fn set_status(&mut self, status: &'static str) {
        self.status = Some(status);
    }

    pub(crate) fn stop_response(&mut self) {
        self.elapsed.stop(Instant::now());
    }

    pub(crate) fn resume_for_commit(&mut self) {
        let start = Instant::now();
        self.elapsed.resume(start);
        self.deferred_commit = Some(start);
    }

    pub(crate) fn commit_finished(&mut self) {
        if let Some(start) = self.deferred_commit.take() {
            self.commit = Some(start.elapsed());
        }
    }

    pub(crate) fn finish(self, statement: &Span) {
        let elapsed = self.elapsed.elapsed(Instant::now());
        #[cfg(test)]
        let elapsed = tests::policy().map_or(elapsed, |(_, elapsed)| elapsed);
        let millis = elapsed.as_secs_f64() * 1_000.0;
        if let Some((total, by_operation)) = DURATIONS.get() {
            total.record(millis, &[]);
            let operation = KeyValue::new("db.operation.name", self.operation);
            if let Some(scan) = &self.scan {
                by_operation.record(
                    millis,
                    &[
                        operation,
                        KeyValue::new("cassie.query.source_path", scan.path),
                    ],
                );
            } else {
                by_operation.record(millis, &[operation]);
            }
        }
        for phase in self.phases() {
            statement.set_attribute(phase.key, phase.value);
        }
        let context = statement.context();
        let original = context.span();
        let span_context = original.span_context();
        #[cfg(test)]
        tests::completed(span_context, millis);
        let crossing = classification(threshold(), elapsed, span_context.is_sampled());
        if crossing == Crossing::None {
            return;
        }
        CROSSINGS.fetch_add(1, Ordering::Relaxed);
        if crossing == Crossing::Event {
            let mut attributes = vec![
                KeyValue::new("db.system.name", "cassie"),
                KeyValue::new("db.operation.name", self.operation),
                KeyValue::new("cassie.query.duration_ms", millis),
            ];
            if let Some(status) = self.status {
                attributes.push(KeyValue::new("db.response.status_code", status));
            }
            if self.operation == "SELECT" {
                attributes.push(KeyValue::new("db.query.summary", self.operation));
            }
            attributes.extend(self.phases());
            if let Some(scan) = &self.scan {
                attributes.extend(scan.attributes());
            }
            original.add_event("cassie.query.slow", attributes);
        } else if span_context.is_valid() {
            let root = tracing::info_span!(
                target: "cassie::otel",
                parent: None,
                "cassie.pgwire.slow_statement",
                otel.kind = "internal",
                db.system.name = "cassie",
                db.operation.name = self.operation,
                db.response.status_code = tracing::field::Empty,
                cassie.query.duration_ms = millis,
            );
            root.add_link(span_context.clone());
            if self.operation == "SELECT" {
                root.set_attribute("db.query.summary", self.operation);
            }
            if let Some(status) = self.status {
                root.record("db.response.status_code", status);
            }
            for phase in self.phases() {
                root.set_attribute(phase.key, phase.value);
            }
            if let Some(scan) = self.scan {
                for attribute in scan.attributes() {
                    root.set_attribute(attribute.key, attribute.value);
                }
            }
            finish_span(root);
        }
    }
}

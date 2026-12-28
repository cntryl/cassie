//! Work receipts from an untimed embedded application run.

use std::sync::{Arc, Mutex};

use cassie::runtime::RuntimeMetricsSnapshot;
use serde_json::{json, Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

use super::{
    fixture::{Database, Query},
    work,
};

#[cfg(test)]
#[path = "observation_tests.rs"]
mod tests;

const MAX_EVENTS: usize = 4096;

pub(super) fn enabled(
    selected: Option<&str>,
    pgwire: bool,
    cpu_profile: bool,
) -> Result<bool, &'static str> {
    match selected {
        None | Some("0") => Ok(false),
        Some("1") if pgwire || cpu_profile => {
            Err("BENCH_APPLICATION_OBSERVE requires embedded execution without CPU profiling")
        }
        Some("1") => Ok(true),
        Some(_) => Err("BENCH_APPLICATION_OBSERVE must be 0 or 1"),
    }
}

pub(super) fn receipt(db: &Database, workload: &str, query: &Query, warmups: usize) -> Value {
    let first = execution(db, query);
    for _ in 0..warmups {
        query
            .verify(&db.execute(&query.sql))
            .unwrap_or_else(|error| panic!("{}: {error}", query.name));
    }
    let repeat = execution(db, query);
    // EXPLAIN must not prime the plan before either observation.
    let plan = db.explain(&query.sql);
    json!({
        "event": "query_observation",
        "workload": workload,
        "query": query.name,
        "first_execution": first,
        "execution": repeat,
        "planned": { "source": "EXPLAIN", "plan": plan },
    })
}

fn execution(db: &Database, query: &Query) -> Value {
    let before = db.cassie.runtime().snapshot();
    let scan_before = db.cassie.midge.query_scan_entries_for_diagnostics();
    let ((result, memory, statement), CaptureData { events, omitted }) =
        capture_typed_work(|| db.observed_request(&query.sql));
    let after = db.cassie.runtime().snapshot();
    let scan_entries = db
        .cassie
        .midge
        .query_scan_entries_for_diagnostics()
        .checked_sub(scan_before)
        .expect("monotonic instrumented scan entry counter");

    query
        .verify(&result)
        .unwrap_or_else(|error| panic!("{error}"));
    let verified_rows = result.row_count();
    let result_bytes = result.admission().bytes();
    drop(result);
    let observed = work::delta(&before, &after, &memory, result_bytes)
        .unwrap_or_else(|error| panic!("{}: {error}", query.name));
    let cache_and_feedback = cache_and_feedback_work(&before, &after);
    assert_eq!(
        memory.current_bytes(),
        0,
        "{}: outstanding request bytes after result drop",
        query.name
    );
    json!({
        "scope": "one_checked_embedded_statement",
        "verified_rows": verified_rows,
        "work": observed,
        "cache_and_feedback": cache_and_feedback,
        "statement_work": {
            "data_reads": statement.data_reads,
            "data_writes": statement.data_writes,
            "temp_writes": statement.temp_writes,
            "search_candidates": statement.candidates,
            "search_results": statement.results,
        },
        "scan_entries": { "unit": "instrumented_scan_entry", "count": scan_entries },
        "typed_profile": {
            "scope": "calling_thread_only",
            "events": events,
            "omitted_events": omitted,
        },
    })
}

fn cache_and_feedback_work(
    before: &RuntimeMetricsSnapshot,
    after: &RuntimeMetricsSnapshot,
) -> Value {
    let delta = |before, after: u64| {
        after
            .checked_sub(before)
            .expect("monotonic cache and feedback diagnostic counter")
    };
    let bypass = |reason| {
        let count = |snapshot: &RuntimeMetricsSnapshot| {
            snapshot
                .execution_result_cache
                .bypass_reasons
                .get(reason)
                .copied()
                .unwrap_or_default()
        };
        delta(count(before), count(after))
    };
    json!({
        "result_cache_bypasses": {
            "disabled": bypass("disabled"),
            "memory_budget": bypass("memory_budget"),
        },
        "feedback": {
            "hits": delta(before.feedback.hits, after.feedback.hits),
            "misses": delta(before.feedback.misses, after.feedback.misses),
            "writes": delta(before.feedback.writes, after.feedback.writes),
        },
        "schema_storage": {
            "writes": delta(before.storage.schema.writes, after.storage.schema.writes),
            "errors": delta(before.storage.schema.errors, after.storage.schema.errors),
        },
    })
}

fn capture_typed_work<T>(run: impl FnOnce() -> T) -> (T, CaptureData) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    // This dispatcher is active only on the thread calling the embedded API.
    let result = tracing::subscriber::with_default(subscriber, run);
    let data = std::mem::take(&mut *capture.0.lock().expect("typed trace receipt"));
    (result, data)
}

#[derive(Default)]
struct CaptureData {
    events: Vec<Value>,
    omitted: usize,
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<CaptureData>>);

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() != "cassie::typed_profile" {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if !matches!(
            fields.0.get("event").and_then(Value::as_str),
            Some(
                "typed_transport_batch"
                    | "typed_plan_work"
                    | "typed_aggregate_complete"
                    | "typed_grouped_aggregate_complete"
                    | "typed_cached_lane_selection_complete"
                    | "typed_join_output_maps"
                    | "typed_join_probe_keys"
                    | "projection_distinct_work"
                    | "sql_execution_result_key_admitted"
            )
        ) {
            return;
        }
        let mut capture = self.0.lock().expect("typed trace receipt");
        if capture.events.len() == MAX_EVENTS {
            capture.omitted += 1;
        } else {
            capture.events.push(Value::Object(fields.0));
        }
    }
}

#[derive(Default)]
struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().into(), Value::from(format!("{value:?}")));
    }
}

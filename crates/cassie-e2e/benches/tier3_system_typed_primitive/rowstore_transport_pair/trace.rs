//! Private typed work receipts from one serial query across the benchmark threads.

use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const MAX_EVENTS: usize = 4096;

#[derive(Clone, Default)]
pub(super) struct Capture(Arc<Mutex<Option<Vec<Value>>>>);

impl Capture {
    pub(super) fn install() -> Self {
        let capture = Self::default();
        let layer = capture.clone().with_filter(filter_fn(|metadata| {
            metadata.target() == "cassie::typed_profile"
        }));
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer))
            .expect("private RowStore witness owns the benchmark process subscriber");
        capture
    }

    pub(super) fn capture<T>(&self, request: impl FnOnce() -> T) -> (T, Vec<Value>) {
        let prior = self.0.lock().expect("trace capture").replace(Vec::new());
        assert!(prior.is_none(), "trace capture already active");
        let result = request();
        let events = self
            .0
            .lock()
            .expect("trace capture")
            .take()
            .expect("active capture");
        assert!(events.len() < MAX_EVENTS, "typed trace overflow");
        (result, events)
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _cx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        if !matches!(
            fields.0.get("event").and_then(Value::as_str),
            Some("typed_transport_batch" | "typed_aggregate_complete" | "typed_plan_work")
        ) {
            return;
        }
        if let Some(events) = self.0.lock().expect("trace capture").as_mut() {
            if events.len() < MAX_EVENTS {
                events.push(Value::Object(fields.0));
            }
        }
    }
}

#[derive(Default)]
struct Fields(Map<String, Value>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().into(), Value::from(format!("{value:?}")));
    }
}

#[derive(Default, Serialize)]
pub(super) struct Work {
    pub(super) transport_batches: usize,
    pub(super) other_transport_batches: usize,
    pub(super) transport_rows: u64,
    pub(super) aggregate_completions: usize,
    pub(super) selected_input_rows: u64,
    document_field_conversions: u64,
    document_identity_conversions: u64,
    value_carrier_slots: u64,
    native_numeric_lanes: u64,
    native_boolean_lanes: u64,
}

impl Work {
    pub(super) fn matches_primitive_conversion(&self, source: &str) -> bool {
        match source {
            "lanes" => self.document_field_conversions == 0 && self.native_numeric_lanes > 0,
            "documents" => self.document_field_conversions > 0,
            _ => false,
        }
    }
}

pub(super) fn work(events: &[Value], source: &str) -> Work {
    let mut work = Work::default();
    for event in events {
        let count = |key: &str| event[key].as_u64().expect("numeric typed trace field");
        match event["event"].as_str() {
            Some("typed_transport_batch") if event["source"] == source => {
                work.transport_batches += 1;
                work.transport_rows += count("rows");
                work.document_field_conversions += count("document_field_lanes");
                work.document_identity_conversions += count("document_identity_lanes");
                work.value_carrier_slots += count("value_carrier_slots");
                work.native_numeric_lanes += count("encoded_numeric_lanes");
                work.native_boolean_lanes += count("encoded_boolean_lanes");
            }
            Some("typed_transport_batch") => work.other_transport_batches += 1,
            Some("typed_aggregate_complete") => {
                work.aggregate_completions += 1;
                work.selected_input_rows += count("selected_input_rows");
            }
            _ => {}
        }
    }
    work
}

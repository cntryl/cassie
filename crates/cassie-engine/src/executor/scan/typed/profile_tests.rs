//! Private profiling observations follow actual completed transport, not plan labels.
use super::*;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

type Record = BTreeMap<String, String>;
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Record>>>);
struct Fields(Record);
impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), value.to_string());
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
}
impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() == "cassie::typed_profile" {
            let mut values = Fields(BTreeMap::new());
            event.record(&mut values);
            self.0.lock().expect("events").push(values.0);
        }
    }
}
/// While one dispatcher is alive, the first thread to reach an event decides
/// for every thread whether it is recorded. A second one makes tracing ask
/// them all, so tests running beside a capture cannot turn its events off.
static SECOND_DISPATCHER: LazyLock<tracing::Dispatch> =
    LazyLock::new(|| tracing::Dispatch::new(tracing_subscriber::registry()));

impl Capture {
    fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        LazyLock::force(&SECOND_DISPATCHER);
        let subscriber = tracing_subscriber::registry().with(self.clone());
        tracing::subscriber::with_default(subscriber, work)
    }
    fn records(&self) -> Vec<Record> {
        self.0.lock().expect("events").clone()
    }
}
fn fixture(encoded: bool) -> (Cassie, CassieSession) {
    fixture_with_result_limit(encoded, None)
}
fn fixture_with_result_limit(
    encoded: bool,
    result_limit: Option<usize>,
) -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    if let Some(limit) = result_limit {
        config.limits.max_result_rows = limit;
    }
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        // JSONB has no lane carrier, so reads that select `r` stay on documents.
        "CREATE TABLE profile_lanes (n BIGINT, b BOOLEAN, r JSONB)",
        "INSERT INTO profile_lanes VALUES (9007199254740993,TRUE,'0.5'),(NULL,TRUE,NULL),(7,NULL,'1.5'),(-2,FALSE,'2.5')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    if encoded {
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX profile_cover ON profile_lanes USING column (n,b)",
                vec![],
            )
            .expect("covering index");
    }
    (cassie, session)
}
fn number(record: &Record, key: &str) -> usize {
    record[key].parse().expect("unsigned observation")
}

#[test]
fn should_observe_document_carriers_at_the_completed_batch_boundary() {
    // Arrange
    let (cassie, session) = fixture(false);
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let capture = Capture::default();

    // Act
    let batch = capture.run(|| {
        let mut stream = TypedScanStream::open(
            &cassie,
            Some(&session),
            "profile_lanes",
            &["n".into(), "r".into()],
            &controls,
        )
        .expect("open")
        .expect("typed");
        stream.next_batch().expect("batch").expect("rows")
    });
    let records = capture.records();

    // Assert
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["source"], "documents");
    assert_eq!(number(&records[0], "rows"), 4);
    assert_eq!(number(&records[0], "document_field_lanes"), 8);
    assert_eq!(number(&records[0], "value_carrier_slots"), 8);
    assert_eq!(
        number(&records[0], "value_carrier_bytes"),
        8 * size_of::<Value>()
    );
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_distinguish_numeric_encoded_lanes_from_native_boolean_lanes() {
    // Arrange
    let (cassie, session) = fixture(true);
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let capture = Capture::default();

    // Act
    capture.run(|| {
        let mut stream = TypedScanStream::open(
            &cassie,
            Some(&session),
            "profile_lanes",
            &["n".into(), "b".into()],
            &controls,
        )
        .expect("open")
        .expect("typed");
        assert!(stream.is_encoded());
        let batch = stream.next_batch().expect("batch").expect("rows");
        assert_eq!(batch.len(), 4);
    });
    let records = capture.records();

    // Assert
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["source"], "encoded");
    assert_eq!(number(&records[0], "encoded_numeric_lanes"), 4);
    assert_eq!(number(&records[0], "encoded_json_lanes"), 0);
    assert_eq!(number(&records[0], "encoded_boolean_lanes"), 4);
    assert_eq!(number(&records[0], "value_carrier_slots"), 0);
    assert_eq!(number(&records[0], "value_carrier_bytes"), 0);
    assert_eq!(number(&records[0], "document_field_lanes"), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_withhold_completion_observations_after_cancellation() {
    // Arrange
    let (cassie, session) = fixture(false);
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
        cancellation.clone(),
    );
    let mut stream = TypedScanStream::open(
        &cassie,
        Some(&session),
        "profile_lanes",
        &["n".into()],
        &controls,
    )
    .expect("open")
    .expect("typed");
    cancellation.cancel();
    let capture = Capture::default();

    // Act
    let result = capture.run(|| stream.next_batch());
    drop(stream);

    // Assert
    assert!(result.is_err());
    assert_eq!(capture.records(), Vec::<Record>::new());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_exact_sql_results_when_observation_collection_is_disabled() {
    // Arrange
    let (cassie, session) = fixture(false);
    let sql = "SELECT SUM(n),COUNT(n),COUNT(*) FROM profile_lanes WHERE b IS NOT FALSE AND n>=0";
    let capture = Capture::default();
    let before = cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    let observed = capture.run(|| cassie.execute_sql(&session, sql, vec![]).expect("observed"));
    let observed_reads = cassie.midge.query_scan_entries_for_diagnostics() - before;
    let plain_before = cassie.midge.query_scan_entries_for_diagnostics();
    let plain =
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            cassie.execute_sql(&session, sql, vec![]).expect("plain")
        });

    // Assert
    assert_eq!(
        observed.rows(),
        &[vec![
            Value::Int64(9_007_199_254_741_000),
            Value::Int64(2),
            Value::Int64(2)
        ]]
    );
    assert_eq!(plain.rows(), observed.rows());
    assert_eq!(
        cassie.midge.query_scan_entries_for_diagnostics() - plain_before,
        observed_reads
    );
    assert_eq!(
        capture
            .records()
            .iter()
            .filter(|record| record
                .get("event")
                .is_some_and(|value| value == "typed_aggregate_complete"))
            .count(),
        1
    );
    drop(observed);
    drop(plain);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_not_label_a_declined_grouped_path_as_typed_aggregate_completion() {
    // Arrange
    let (cassie, session) = fixture(false);
    let capture = Capture::default();

    // Act
    let result = capture.run(|| {
        cassie
            .execute_sql(
                &session,
                "SELECT b,COUNT(*) FROM profile_lanes GROUP BY b",
                vec![],
            )
            .expect("scalar grouped path")
    });

    // Assert
    assert_eq!(result.rows().len(), 3);
    assert!(capture.records().iter().all(|record| record
        .get("event")
        .is_none_or(|value| value != "typed_aggregate_complete")));
}

#[test]
fn should_withhold_transport_observations_after_admission_rejection() {
    // Arrange
    let (cassie, session) = fixture(false);
    let limits = crate::config::CassieRuntimeLimits {
        query_memory_budget_bytes: 0,
        ..crate::config::CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let capture = Capture::default();

    // Act
    let result = capture.run(|| {
        TypedScanStream::open(
            &cassie,
            Some(&session),
            "profile_lanes",
            &["n".into()],
            &controls,
        )
    });

    // Assert
    assert!(result.is_err());
    assert_eq!(capture.records(), Vec::<Record>::new());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_completed_batch_events_attempt_scoped_when_result_admission_fails() {
    // Arrange
    let (cassie, session) = fixture_with_result_limit(false, Some(0));
    let capture = Capture::default();

    // Act
    let result = capture.run(|| {
        cassie.execute_sql(
            &session,
            "SELECT SUM(n) FROM profile_lanes WHERE b IS TRUE AND n>=0",
            vec![],
        )
    });
    let records = capture.records();

    // Assert
    assert!(result.is_err());
    assert!(records.iter().any(|record| record
        .get("event")
        .is_some_and(|value| value == "typed_transport_batch")));
    assert!(records.iter().all(|record| record
        .get("event")
        .is_none_or(|value| value != "typed_aggregate_complete")));
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_separate_identity_clones_from_payload_field_visits() {
    // Arrange
    let (cassie, session) = fixture(false);
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let capture = Capture::default();

    // Act
    capture.run(|| {
        let mut stream = TypedScanStream::open(
            &cassie,
            Some(&session),
            "profile_lanes",
            &["_id".into(), "n".into()],
            &controls,
        )
        .expect("open identity source")
        .expect("typed");
        let batch = stream.next_batch().expect("batch").expect("rows");
        assert_eq!(batch.len(), 4);
    });
    let records = capture.records();

    // Assert
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["source"], "documents");
    assert_eq!(number(&records[0], "document_identity_lanes"), 4);
    assert_eq!(number(&records[0], "document_field_lanes"), 4);
    assert_eq!(number(&records[0], "value_carrier_slots"), 8);
    assert_eq!(
        number(&records[0], "value_carrier_bytes"),
        8 * size_of::<Value>()
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_retain_native_boolean_backing_through_repeated_selected_aliases() {
    // Arrange
    let (cassie, session) = fixture(true);
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut stream = TypedScanStream::open(
        &cassie,
        Some(&session),
        "profile_lanes",
        &["b".into()],
        &controls,
    )
    .expect("open")
    .expect("typed");
    let owner = Arc::downgrade(&stream.encoded.as_ref().expect("encoded").segments[0].fields[0]);
    // Act
    let batch = stream.next_batch().expect("batch").expect("rows");
    let expected = batch.value(0, 0).expect("first logical value");
    let first = batch.slice(&controls, 0, 1).expect("slice");
    let alias = first.clone();
    drop(first);
    drop(batch);
    while stream.next_batch().expect("advance").is_some() {}
    drop(stream);
    // Assert
    assert!(owner.upgrade().is_some());
    assert!(controls.current_query_memory_bytes() > 0);
    assert_eq!(alias.value(0, 0).expect("retained value"), expected);
    drop(alias);
    assert!(owner.upgrade().is_none());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_complete_plain_boolean_sql_without_json_value_transport() {
    // Arrange
    let (cassie, session) = fixture(true);
    let capture = Capture::default();
    // Act
    let result = capture.run(|| {
        cassie
            .execute_sql(
                &session,
                "SELECT SUM(n),COUNT(n),COUNT(*) FROM profile_lanes WHERE b IS NOT FALSE AND n>=0",
                vec![],
            )
            .expect("SQL")
    });
    let records = capture.records();
    // Assert
    assert_eq!(
        result.rows(),
        &[vec![
            Value::Int64(9_007_199_254_741_000),
            Value::Int64(2),
            Value::Int64(2)
        ]]
    );
    assert_eq!(
        result
            .columns()
            .iter()
            .map(|column| column.type_oid)
            .collect::<Vec<_>>(),
        vec![1700, 20, 20]
    );
    let batches = records
        .iter()
        .filter(|record| {
            record
                .get("event")
                .is_some_and(|value| value == "typed_transport_batch")
        })
        .collect::<Vec<_>>();
    assert_eq!(batches.len(), 1);
    assert_eq!(number(batches[0], "encoded_boolean_lanes"), 4);
    assert_eq!(number(batches[0], "encoded_json_lanes"), 0);
    assert_eq!(number(batches[0], "value_carrier_slots"), 0);
    assert_eq!(
        records
            .iter()
            .filter(|record| record
                .get("event")
                .is_some_and(|value| value == "typed_aggregate_complete"))
            .count(),
        1
    );
}

#[test]
fn should_preserve_staged_visibility_outside_native_boolean_acceleration() {
    // Arrange
    let (cassie, session) = fixture(true);
    for sql in [
        "BEGIN",
        "UPDATE profile_lanes SET b=TRUE WHERE n=7",
        "INSERT INTO profile_lanes (n,b) VALUES (5,TRUE)",
        "DELETE FROM profile_lanes WHERE n=9007199254740993",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("staged changes");
    }
    let capture = Capture::default();
    let sql = "SELECT SUM(n),COUNT(n),COUNT(*) FROM profile_lanes WHERE b IS TRUE AND n>=0";
    // Act
    let staged = capture.run(|| {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("staged aggregate")
    });
    let records = capture.records();
    cassie
        .execute_sql(&session, "ROLLBACK", vec![])
        .expect("rollback");
    let restored = cassie
        .execute_sql(&session, sql, vec![])
        .expect("committed source");
    // Assert
    assert_eq!(
        staged.rows(),
        &[vec![Value::Int64(12), Value::Int64(2), Value::Int64(2)]]
    );
    assert_eq!(
        restored.rows(),
        &[vec![
            Value::Int64(9_007_199_254_740_993),
            Value::Int64(1),
            Value::Int64(1)
        ]]
    );
    let batches = records
        .iter()
        .filter(|record| {
            record
                .get("event")
                .is_some_and(|value| value == "typed_transport_batch")
        })
        .collect::<Vec<_>>();
    assert!(batches.iter().any(|record| record
        .get("source")
        .is_some_and(|value| value == "documents")));
    assert!(batches
        .iter()
        .all(|record| number(record, "encoded_boolean_lanes") == 0));
    drop(staged);
    drop(restored);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

fn integer_fixture(rows: &str) -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE integer_lanes (id INTEGER PRIMARY KEY, day INTEGER, qty INTEGER, note TEXT)",
        &format!("INSERT INTO integer_lanes VALUES {rows}"),
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

/// Every batch's source and its `(day, qty)` rows, in scan order.
fn integer_scan(
    cassie: &Cassie,
    session: &CassieSession,
    capture: &Capture,
) -> (Vec<String>, Vec<(Value, Value)>) {
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let rows = capture.run(|| {
        let mut stream = TypedScanStream::open(
            cassie,
            Some(session),
            "integer_lanes",
            &["day".into(), "qty".into()],
            &controls,
        )
        .expect("open")
        .expect("typed");
        let mut rows = Vec::new();
        while let Some(batch) = stream.next_batch().expect("batch") {
            for lane in 0..batch.len() {
                rows.push((
                    batch.value(0, lane).expect("day"),
                    batch.value(1, lane).expect("qty"),
                ));
            }
        }
        rows
    });
    assert_eq!(controls.current_query_memory_bytes(), 0);
    let sources = capture
        .records()
        .iter()
        .map(|record| record["source"].clone())
        .collect();
    (sources, rows)
}

#[test]
fn should_read_integer_projections_as_lanes_without_value_carriers() {
    // Arrange
    let (cassie, session) = integer_fixture("(1,10,-1,'a'),(2,20,-2,'b'),(3,30,-3,'c')");
    let capture = Capture::default();

    // Act
    let (sources, rows) = integer_scan(&cassie, &session, &capture);
    let records = capture.records();

    // Assert
    assert_eq!(sources, ["lanes"]);
    assert_eq!(number(&records[0], "value_carrier_slots"), 0);
    assert_eq!(
        rows,
        [
            (Value::Int64(10), Value::Int64(-1)),
            (Value::Int64(20), Value::Int64(-2)),
            (Value::Int64(30), Value::Int64(-3)),
        ]
    );
}

#[test]
fn should_read_null_integers_as_invalid_lanes_without_leaving_the_lane_page() {
    // Arrange
    let (cassie, session) = integer_fixture("(1,10,-1,'a'),(2,NULL,-2,'b'),(3,30,-3,'c')");
    let capture = Capture::default();

    // Act
    let (sources, rows) = integer_scan(&cassie, &session, &capture);

    // Assert
    assert_eq!(sources, ["lanes"]);
    assert_eq!(
        rows,
        [
            (Value::Int64(10), Value::Int64(-1)),
            (Value::Null, Value::Int64(-2)),
            (Value::Int64(30), Value::Int64(-3)),
        ]
    );
}

#[test]
fn should_read_every_lane_carrier_type_like_the_document_path() {
    // Arrange
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE mixed_lanes (id INTEGER PRIMARY KEY, note TEXT, flag BOOLEAN, born DATE)",
        "INSERT INTO mixed_lanes VALUES (1,'caf\u{e9}',TRUE,'2025-07-01'),\
         (2,NULL,NULL,NULL),(3,'',FALSE,'1999-12-31')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let scan = |fields: &[&str], skip: usize| {
        let fields = fields
            .iter()
            .map(|field| (*field).to_owned())
            .collect::<Vec<_>>();
        let mut stream =
            TypedScanStream::open(&cassie, Some(&session), "mixed_lanes", &fields, &controls)
                .expect("open")
                .expect("typed");
        let mut rows = Vec::new();
        while let Some(batch) = stream.next_batch().expect("batch") {
            for lane in 0..batch.len() {
                rows.push(
                    (skip..fields.len())
                        .map(|column| batch.value(column, lane).expect("value"))
                        .collect::<Vec<_>>(),
                );
            }
        }
        rows
    };
    // The row identity keeps the oracle scan on documents.
    let expected = scan(&["_id", "note", "flag", "born"], 1);
    let capture = Capture::default();

    // Act
    let rows = capture.run(|| scan(&["note", "flag", "born"], 0));
    let sources = capture
        .records()
        .iter()
        .map(|record| record["source"].clone())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(sources, ["lanes"]);
    assert_eq!(rows, expected);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_read_staged_transaction_rows_through_documents() {
    // Arrange
    let (cassie, session) = integer_fixture("(1,10,-1,'a')");
    for sql in ["BEGIN", "INSERT INTO integer_lanes VALUES (2,20,-2,'b')"] {
        cassie.execute_sql(&session, sql, vec![]).expect("stage");
    }
    let capture = Capture::default();

    // Act
    let (sources, rows) = integer_scan(&cassie, &session, &capture);

    // Assert
    assert!(sources.iter().all(|source| source == "documents"));
    assert_eq!(
        rows,
        [
            (Value::Int64(10), Value::Int64(-1)),
            (Value::Int64(20), Value::Int64(-2)),
        ]
    );
}

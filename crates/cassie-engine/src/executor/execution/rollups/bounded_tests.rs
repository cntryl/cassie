use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    build_rollup_rows, refresh_rollup_data, refresh_rollups_for_source, stable_rollup_row_id,
    value_to_json, Cassie, QueryError, RollupMeta, RollupSourceChangeReport, RollupState,
};
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

const SOURCE: &str = "postgres.public.bounded_rollup_events";
const ROLLUP: &str = "postgres.public.bounded_rollup_hourly";
const LOW_BUDGET: usize = 256 * 1024;

#[test]
fn should_refresh_an_hourly_integer_rollup_with_bounded_source_memory() {
    // Arrange
    let fixture = Fixture::new();
    let wide = "x".repeat(16 * 1024);
    let input = [
        (Some("a"), Some("2026-01-01T00:05:00Z"), Some(-3)),
        (Some("a"), Some("2026-01-01T00:35:00Z"), Some(1)),
        (None, Some("2026-01-01T01:15:00Z"), None),
        (Some("b"), None, Some(0)),
    ];
    fixture.put((0..24).map(|index| {
        let (tenant, timestamp, amount) = input[index % input.len()];
        (
            Some(format!("1-wide-{index:02}")),
            json!({"tenant": tenant, "event_at": timestamp, "amount": amount, "ignored": wide}),
        )
    }));
    let generation = fixture.generation();
    fixture
        .cassie
        .midge
        .record_rollup_maintenance_failure(
            SOURCE,
            generation,
            &cassie_storage::StorageError::Execution("seeded test debt".into()),
        )
        .unwrap();
    let reference = fixture.reference_output();
    let controls = controls(LOW_BUDGET);

    // Act
    fixture.refresh_maintenance(&controls);
    let first = fixture.output();
    fixture.refresh_maintenance(&controls);

    // Assert
    assert_eq!(first, reference);
    assert_eq!(fixture.output(), first);
    let totals = first
        .values()
        .map(|payload| {
            (
                payload["tenant"].as_str(),
                (
                    payload["total"].as_i64().unwrap(),
                    payload["amount_sum"].as_i64(),
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        totals,
        BTreeMap::from([
            (None, (6, None)),
            (Some("a"), (12, Some(-12))),
            (Some("b"), (6, Some(0))),
            (Some("baseline"), (1, Some(3))),
        ])
    );
    let rollup = fixture.rollup();
    assert_eq!(rollup.state, RollupState::Ready);
    assert_eq!(rollup.refresh_cursor.source_generation, generation);
    assert_eq!(
        fixture
            .cassie
            .midge
            .maintenance_debt_for(SOURCE, "rollup")
            .unwrap(),
        None
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_a_nullable_column_count_on_the_generic_rollup_path() {
    // Arrange
    let fixture = Fixture::with_count_argument("amount");
    fixture.put([
        (
            Some("1-null-amount".to_owned()),
            json!({"tenant": "baseline", "event_at": "2026-01-02T00:10:00Z", "amount": null}),
        ),
        (
            Some("2-negative-amount".to_owned()),
            json!({"tenant": "baseline", "event_at": "2026-01-02T00:20:00Z", "amount": -2}),
        ),
    ]);
    let reference = fixture.reference_output();
    let used_bounded = Rc::new(Cell::new(false));
    let observed = Rc::clone(&used_bounded);
    let _probe = RowProbe::install(move |_, _| {
        observed.set(true);
        None
    });
    let controls = controls(LOW_BUDGET);

    // Act
    fixture.refresh(&controls).unwrap();
    let output = fixture.output();

    // Assert
    assert!(!used_bounded.get());
    assert_eq!(output, reference);
    assert_eq!(output.len(), 1);
    let payload = output.values().next().unwrap();
    assert_eq!(payload["total"], json!(2));
    assert_eq!(payload["amount_sum"], json!(1));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_the_rollup_when_a_late_source_read_is_canceled() {
    // Arrange
    let fixture = Fixture::new();
    fixture.put_additional_rows();
    let before = fixture.published();
    let folded = Rc::new(Cell::new(0));
    let observed = Rc::clone(&folded);
    let _probe = RowProbe::install(move |index, _| {
        observed.set(index + 1);
        None
    });
    let native = query_scan_control_test_guard();
    let controls = controls(LOW_BUDGET);
    set_query_scan_cancellation_after_entries(Some(3));

    // Act
    let error = fixture.refresh(&controls).unwrap_err();
    drop(native);

    // Assert
    assert!(matches!(
        error,
        QueryError::Cassie(CassieError::QueryCanceled)
    ));
    assert_eq!(folded.get(), 2);
    assert_eq!(fixture.published(), before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_the_rollup_when_later_group_memory_is_refused() {
    // Arrange
    let fixture = Fixture::new();
    fixture.put_additional_rows();
    let before = fixture.published();
    let controls = controls(LOW_BUDGET);
    let charged = Rc::new(Cell::new(0));
    let _probe = hold_memory_during_the_second_fold(&charged);

    // Act
    let error = fixture.refresh(&controls).unwrap_err();

    // Assert
    assert!(matches!(
        error,
        QueryError::Cassie(CassieError::ResourceLimit(_))
    ));
    assert!(charged.get() > 0);
    assert_eq!(fixture.published(), before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_report_a_late_source_cancellation_after_group_memory_is_refused() {
    // Arrange
    let fixture = Fixture::new();
    fixture.put_additional_rows();
    let before = fixture.published();
    let charged = Rc::new(Cell::new(0));
    let _probe = hold_memory_during_the_second_fold(&charged);
    let native = query_scan_control_test_guard();
    let controls = controls(LOW_BUDGET);
    set_query_scan_cancellation_after_entries(Some(3));

    // Act
    let error = fixture.refresh(&controls).unwrap_err();
    drop(native);

    // Assert
    assert!(matches!(
        error,
        QueryError::Cassie(CassieError::QueryCanceled)
    ));
    assert!(charged.get() > 0);
    assert_eq!(fixture.published(), before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_rollup_publication_when_the_source_generation_advances_during_the_fold() {
    // Arrange
    let fixture = Fixture::new();
    fixture.put_additional_rows();
    let before = fixture.published();
    let generation = fixture.generation();
    let writer = Arc::clone(&fixture.cassie.midge);
    let _probe = RowProbe::install(move |index, _| {
        if index == 1 {
            let writer = Arc::clone(&writer);
            std::thread::spawn(move || {
                writer
                    .put_documents(
                        SOURCE,
                        vec![(
                            Some("3-concurrent".to_string()),
                            json!({"tenant": "fresh", "event_at": "2026-01-01T04:01:00Z", "amount": 99}),
                        )],
                    )
                    .unwrap();
            })
            .join()
            .unwrap();
        }
        None
    });
    let controls = controls(LOW_BUDGET);

    // Act
    let error = fixture.refresh(&controls).unwrap_err();

    // Assert
    assert!(error
        .to_string()
        .contains("source changed while rollup output was being prepared"));
    assert!(fixture.generation() > generation);
    assert_eq!(fixture.published(), before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2052.
#[test]
fn should_preserve_ready_rollup_when_debt_changes_at_the_same_generation() {
    // Arrange
    let fixture = Fixture::new();
    let before = fixture.published();
    let generation = fixture.generation();
    let store = Arc::clone(&fixture.cassie.midge);
    let failure = cassie_storage::StorageError::Execution("seed rollup maintenance debt".into());
    store
        .record_rollup_maintenance_failure(SOURCE, generation, &failure)
        .unwrap();
    let replacement = Rc::new(RefCell::new(None));
    let observed = Rc::clone(&replacement);
    let _probe = RowProbe::install(move |index, _| {
        if index == 0 {
            store
                .record_rollup_maintenance_failure(SOURCE, generation, &failure)
                .unwrap();
            observed.replace(store.maintenance_debt_for(SOURCE, "rollup").unwrap());
        }
        None
    });
    let controls = controls(LOW_BUDGET);

    // Act
    fixture.refresh_maintenance(&controls);

    // Assert
    assert_eq!(fixture.generation(), generation);
    assert_eq!(fixture.published(), before);
    let replacement = replacement.take().expect("debt replaced during the scan");
    assert_eq!(replacement.retry_count, 2);
    assert_eq!(
        fixture
            .cassie
            .midge
            .maintenance_debt_for(SOURCE, "rollup")
            .unwrap(),
        Some(replacement)
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

struct Fixture {
    cassie: Cassie,
}

/// Refs #2052.
#[test]
fn should_publish_a_newer_source_commit_while_an_old_rollup_scan_is_paused() {
    use crate::types::Value::{Int64, String as Text};

    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-rollup-refresh-{}", uuid::Uuid::new_v4()));
    let open = || {
        let cassie =
            Cassie::new_local_with_data_dir_and_config(&path, CassieRuntimeConfig::default())
                .expect("open local rollup test store");
        cassie.startup().expect("start local rollup test engine");
        cassie
    };
    let fixture = Fixture::with_cassie(open(), "*");
    let read = |cassie: &Cassie| {
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(
                &session,
                "SELECT tenant, COUNT(*), SUM(amount) FROM bounded_rollup_events \
                 GROUP BY time_bucket('1 hour', event_at), tenant ORDER BY tenant",
                vec![],
            )
            .map(|result| result.rows().to_vec())
    };
    let write = |cassie: &Cassie, tenant: &str, amount: i64| {
        let session = cassie.create_session("root", None);
        cassie.execute_sql(
            &session,
            &format!(
                "INSERT INTO bounded_rollup_events (tenant, event_at, amount) \
                 VALUES ('{tenant}', '2026-01-02T00:20:00Z', {amount})"
            ),
            vec![],
        )
    };
    let timeout = Duration::from_secs(5);

    // Act
    let (completed, pending_rows, during, first, second) = std::thread::scope(|scope| {
        let (paused, reached) = mpsc::channel();
        let (resume, released) = mpsc::channel();
        let (finished, completed) = mpsc::channel();
        let cassie = &fixture.cassie;
        let first = scope.spawn(move || {
            let mut once = Some((paused, released));
            let _probe = RowProbe::install(move |_, _| {
                if let Some((paused, released)) = once.take() {
                    paused.send(()).expect("signal source scan");
                    released
                        .recv_timeout(timeout * 3)
                        .expect("release source scan");
                }
                None
            });
            write(cassie, "first", 11)
        });
        let reached = reached.recv_timeout(timeout);
        let pending_rows = reached.is_ok().then(|| read(cassie));
        let second = scope.spawn(move || {
            let result = write(cassie, "second", 17);
            let _ = finished.send(());
            result
        });
        let completed = completed.recv_timeout(timeout);
        let during = completed.is_ok().then(|| read(cassie));
        let _ = resume.send(());
        reached.expect("old refresh reached the source scan");
        (
            completed,
            pending_rows,
            during,
            first.join().expect("old writer thread"),
            second.join().expect("concurrent writer thread"),
        )
    });
    let after = read(&fixture.cassie);
    let generation = fixture.generation();
    let fresh = fixture.rollup().is_fresh(generation);
    let pending = fixture.cassie.midge.has_rollup_maintenance_debt(SOURCE);
    fixture.cassie.shutdown();
    drop(fixture);
    let reopened = open();
    let recovered = read(&reopened);
    let recovered_fresh = reopened
        .catalog
        .get_rollup(ROLLUP)
        .is_some_and(|meta| meta.is_fresh(generation));
    reopened.shutdown();
    drop(reopened);
    std::fs::remove_dir_all(path).expect("remove local rollup test store");

    // Assert
    let expected = vec![
        vec![Text("baseline".into()), Int64(1), Int64(3)],
        vec![Text("first".into()), Int64(1), Int64(11)],
        vec![Text("second".into()), Int64(1), Int64(17)],
    ];
    completed.expect("the second source write completed before the first scan resumed");
    first.expect("old source write completed");
    second.expect("concurrent source write completed");
    assert_eq!(pending_rows.unwrap().unwrap(), expected[..2]);
    assert_eq!(during.unwrap().unwrap(), expected);
    assert_eq!(after.unwrap(), expected);
    assert!(fresh);
    assert!(!pending.unwrap());
    assert_eq!(recovered.unwrap(), expected);
    assert!(recovered_fresh);
}

impl Fixture {
    fn new() -> Self {
        Self::with_count_argument("*")
    }

    fn with_count_argument(argument: &str) -> Self {
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        cassie.startup().unwrap();
        Self::with_cassie(cassie, argument)
    }

    fn with_cassie(cassie: Cassie, argument: &str) -> Self {
        let session = cassie.create_session("root", None);
        let fixture = Self { cassie };
        fixture.cassie.execute_sql(
            &session,
            "CREATE TABLE bounded_rollup_events (tenant TEXT, event_at TIMESTAMP, amount INTEGER, ignored TEXT)",
            vec![],
        ).unwrap();
        fixture.put([(
            Some("0-baseline".to_string()),
            json!({"tenant": "baseline", "event_at": "2026-01-02T00:01:00Z", "amount": 3}),
        )]);
        fixture.cassie.execute_sql(
            &session,
            &format!("CREATE ROLLUP bounded_rollup_hourly ON bounded_rollup_events USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT({argument}) AS total, SUM(amount) AS amount_sum"),
            vec![],
        ).unwrap();
        fixture
    }

    fn put(&self, documents: impl IntoIterator<Item = (Option<String>, Value)>) {
        self.cassie
            .midge
            .put_documents(SOURCE, documents.into_iter().collect())
            .unwrap();
    }

    fn put_additional_rows(&self) {
        self.put((0..3).map(|index| {
            (
                Some(format!("1-new-{index}")),
                json!({"tenant": "new", "event_at": "2026-01-01T00:00:00Z", "amount": index}),
            )
        }));
    }

    fn generation(&self) -> u64 {
        self.cassie.midge.collection_generation(SOURCE).unwrap()
    }

    fn rollup(&self) -> RollupMeta {
        self.cassie.catalog.get_rollup(ROLLUP).unwrap()
    }

    fn output(&self) -> BTreeMap<String, Value> {
        self.cassie
            .midge
            .scan_documents(&self.rollup().output_collection)
            .unwrap()
            .into_iter()
            .map(|document| (document.id, document.payload))
            .collect()
    }

    fn published(&self) -> (RollupMeta, Vec<RollupMeta>, BTreeMap<String, Value>) {
        (
            self.rollup(),
            self.cassie.midge.list_rollups().unwrap(),
            self.output(),
        )
    }

    fn reference_output(&self) -> BTreeMap<String, Value> {
        let meta = self.rollup();
        build_rollup_rows(
            &self.cassie,
            &meta,
            &HashMap::new(),
            &controls(4 * 1024 * 1024),
        )
        .unwrap()
        .into_iter()
        .map(|row| {
            let payload = Value::Object(
                row.into_entries()
                    .into_iter()
                    .map(|(name, value)| (name.into(), value_to_json(value).unwrap()))
                    .collect(),
            );
            (stable_rollup_row_id(&meta, &payload).unwrap(), payload)
        })
        .collect()
    }

    fn refresh(&self, controls: &QueryExecutionControls) -> Result<(), QueryError> {
        refresh_rollup_data(&self.cassie, ROLLUP, &HashMap::new(), controls)
    }

    fn refresh_maintenance(&self, controls: &QueryExecutionControls) {
        refresh_rollups_for_source(
            &self.cassie,
            SOURCE,
            &RollupSourceChangeReport::default(),
            None,
            &HashMap::new(),
            controls,
            false,
        )
        .unwrap();
    }
}

fn controls(query_memory_budget_bytes: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

fn hold_memory_during_the_second_fold(charged: &Rc<Cell<usize>>) -> RowProbe {
    let observed = Rc::clone(charged);
    RowProbe::install(move |index, controls| {
        (index == 1).then(|| {
            let used = controls.current_query_memory_bytes();
            observed.set(used);
            controls
                .reserve_query_memory(controls.request_memory().budget() - used)
                .unwrap()
        })
    })
}

type ObserveRow = Box<dyn FnMut(usize, &QueryExecutionControls) -> Option<QueryMemoryReservation>>;

thread_local! {
    static ROW_PROBE: RefCell<Option<ObserveRow>> = const { RefCell::new(None) };
}

struct RowProbe;

impl RowProbe {
    fn install(
        observer: impl FnMut(usize, &QueryExecutionControls) -> Option<QueryMemoryReservation> + 'static,
    ) -> Self {
        assert!(ROW_PROBE.with(|slot| slot.borrow_mut().replace(Box::new(observer)).is_none()));
        Self
    }
}

impl Drop for RowProbe {
    fn drop(&mut self) {
        drop(ROW_PROBE.with(|slot| slot.borrow_mut().take()));
    }
}

pub(super) fn before_fold(
    index: usize,
    controls: &QueryExecutionControls,
) -> Option<QueryMemoryReservation> {
    ROW_PROBE.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .and_then(|observe| observe(index, controls))
    })
}

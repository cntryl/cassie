use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use super::enforce_retention_policy;
use crate::app::{Cassie, CassieSession};
use crate::catalog::{RetentionPolicyMeta, RetentionPolicyState};
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::executor::QueryError;
use crate::sql::ast::{EnforceRetentionPolicyStatement, RetentionEnforcementMode};
use crate::types::Value;
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

const POLICY: &str = "postgres.public.retention_probe_policy";
const TABLE: &str = "postgres.public.retention_probe";
const LOW_BUDGET: usize = 256 * 1024;
const AT: &str = "2026-01-10T00:00:00Z";
const EARLY: &str = "2026-01-01T00:00:00Z";

#[test]
fn should_enforce_retention_within_the_budget_for_unexpired_rows() {
    // Arrange
    for with_rollup in [false, true] {
        let fixture = Fixture::new("");
        fixture.sql("CREATE INDEX retention_probe_time_idx ON retention_probe USING time_series (event_at) WITH (bucket_width = '1 hour', partition_by = tenant)");
        let fill = "x".repeat(1536);
        for id in 0..64 {
            fixture.sql(&format!(
                "INSERT INTO retention_probe (id,tenant,event_at,amount,status) VALUES ({id}, 'tenant-{}', '2026-01-{:02}T{:02}:00:00Z', {id}, '{fill}')",
                id % 4,
                9 + id / 24,
                id % 24,
            ));
        }
        if with_rollup {
            fixture.create_rollup();
        }
        let before = fixture.snapshot();
        let controls = query_controls(LOW_BUDGET);

        // Act
        let result = fixture.enforce(AT, &controls).unwrap();
        let after = fixture.snapshot();

        // Assert
        assert_eq!(result.command(), "ENFORCE RETENTION 0");
        assert_eq!(
            fixture.rows("SELECT id FROM retention_probe ORDER BY id"),
            expected_ids(0..64)
        );
        // This comparison observes stored rollup rows. The existing refresh
        // phase has its own policy for recording maintenance debt.
        assert_eq!(before, after);
        assert_eq!(fixture.policy().last_skipped_rows, 0);
    }
}

#[test]
fn should_keep_cutoff_rows_during_explicit_retention() {
    // Arrange
    for storage in ["", " WITH (storage = column_store)"] {
        let fixture = Fixture::new(storage);
        fixture.sql("INSERT INTO retention_probe (id,tenant,event_at,amount) VALUES (10,'t','2026-01-07T23:59:59.999999Z',3), (20,'t','2026-01-08T00:00:00Z',5), (30,'t',NULL,7)");

        // Act
        let result = fixture.enforce(AT, &query_controls(LOW_BUDGET)).unwrap();
        let policy = fixture.policy();

        // Assert
        assert_eq!(result.command(), "ENFORCE RETENTION 1");
        assert_eq!(
            fixture.rows("SELECT id FROM retention_probe ORDER BY id"),
            expected_ids([20, 30])
        );
        assert_eq!((policy.last_deleted_rows, policy.last_skipped_rows), (1, 1));
        assert_eq!(policy.state, RetentionPolicyState::Ready);
    }
}

#[test]
fn should_cancel_late_retention_reads_before_mutation() {
    // Arrange
    let fixture = Fixture::with_referential_action();
    let prior = fixture.policy();
    let before = fixture.snapshot();
    let reads = Rc::new(Cell::new(0));
    let observed = Rc::clone(&reads);
    let probe = AdmissionProbe::install(usize::MAX, move |count, _| {
        observed.set(count + 1);
        None
    });
    let native_guard = query_scan_control_test_guard();
    let controls = query_controls(LOW_BUDGET);
    set_query_scan_cancellation_after_entries(Some(3));

    // Act
    let failure = fixture.enforce(AT, &controls).unwrap_err();
    drop(native_guard);
    drop(probe);

    // Assert
    assert_eq!(reads.get(), 2);
    assert_sqlstate(failure, "57014");
    fixture.assert_failure_preserved(&before, &prior);
    fixture.assert_retry();
}

#[test]
fn should_refuse_late_retention_id_admission_before_mutation() {
    // Arrange
    let fixture = Fixture::with_referential_action();
    let prior = fixture.policy();
    let before = fixture.snapshot();
    let reads = Rc::new(Cell::new(0));
    let observed = Rc::clone(&reads);
    let probe = AdmissionProbe::install(1, move |count, controls| {
        observed.set(count);
        let remaining = controls.query_memory_budget_bytes - controls.current_query_memory_bytes();
        Some(controls.reserve_query_memory(remaining).unwrap())
    });

    // Act
    let failure = fixture
        .enforce(AT, &query_controls(LOW_BUDGET))
        .unwrap_err();
    drop(probe);

    // Assert
    assert_eq!(reads.get(), 1);
    assert_sqlstate(failure, "54000");
    fixture.assert_failure_preserved(&before, &prior);
    fixture.assert_retry();
}

#[test]
fn should_release_each_consumed_retention_id_payload() {
    // Arrange
    let fixture = Fixture::with_referential_action();
    let controls = query_controls(LOW_BUDGET);
    let policy = fixture.policy();
    let cutoff = super::parse_timestamp("2026-01-08T00:00:00Z").unwrap();
    let eligible =
        super::explicit_scan::collect_eligible_rows(&fixture.cassie, &policy, cutoff, &controls)
            .unwrap();
    let directory = eligible.ids.capacity() * std::mem::size_of::<String>();
    let first_bytes = eligible.ids[0].capacity();
    let second_bytes = eligible.ids[1].capacity();
    let mut observed = Vec::new();

    // Act
    eligible
        .consume(|id| {
            observed.push((id.to_owned(), controls.current_query_memory_bytes()));
            Ok(())
        })
        .unwrap();

    // Assert
    assert_eq!(
        observed,
        [
            ("row-a".to_owned(), directory + first_bytes + second_bytes),
            ("row-b".to_owned(), directory + second_bytes),
        ]
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
    with_children: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct StoredRows {
    source: Vec<(String, serde_json::Value)>,
    children: Vec<(String, serde_json::Value)>,
    rollup: Vec<(String, serde_json::Value)>,
}

impl Fixture {
    fn new(storage: &str) -> Self {
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        let this = Self {
            cassie,
            session,
            with_children: false,
        };
        this.sql(&format!("CREATE TABLE retention_probe (id INT PRIMARY KEY, tenant TEXT, event_at TIMESTAMP, amount INT, status TEXT){storage}"));
        this.sql("CREATE RETENTION POLICY retention_probe_policy ON retention_probe USING event_at RETAIN FOR '2 days'");
        this
    }

    fn with_referential_action() -> Self {
        let mut this = Self::new("");
        for (key, id, at, amount) in [
            ("row-a", 100, "2026-01-07T23:59:59.999999Z", 3),
            ("row-b", 200, "2026-01-07T22:00:00Z", 5),
            ("row-c", 300, "2026-01-09T00:00:00Z", 7),
        ] {
            this.cassie
                .midge
                .put_documents(
                    TABLE,
                    vec![(
                        Some(key.into()),
                        serde_json::json!({
                            "id": id, "tenant": "t", "event_at": at, "amount": amount,
                        }),
                    )],
                )
                .unwrap();
        }
        this.sql("CREATE TABLE retention_probe_child (id INT PRIMARY KEY, source_id INT, CONSTRAINT retention_probe_child_fk FOREIGN KEY (source_id) REFERENCES retention_probe(id) ON DELETE CASCADE)");
        this.sql("INSERT INTO retention_probe_child VALUES (1,100), (2,200), (3,300)");
        this.with_children = true;
        this.create_rollup();
        this.enforce(EARLY, &query_controls(LOW_BUDGET)).unwrap();
        this
    }

    fn sql(&self, query: &str) -> QueryResult {
        self.cassie
            .execute_sql(&self.session, query, vec![])
            .unwrap_or_else(|error| panic!("{query}: {error}"))
    }

    fn rows(&self, query: &str) -> Vec<Vec<Value>> {
        self.sql(query).rows().to_vec()
    }

    fn create_rollup(&self) {
        self.sql("CREATE ROLLUP retention_probe_hourly ON retention_probe USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total, SUM(amount) AS amount_sum");
    }

    fn enforce(
        &self,
        at: &str,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, QueryError> {
        enforce_retention_policy(
            &self.cassie,
            None,
            &EnforceRetentionPolicyStatement {
                name: POLICY.into(),
                at: at.into(),
                mode: RetentionEnforcementMode::At,
            },
            &std::collections::HashMap::new(),
            controls,
        )
    }

    fn policy(&self) -> RetentionPolicyMeta {
        self.cassie
            .midge
            .list_retention_policies()
            .unwrap()
            .into_iter()
            .find(|policy| policy.name == POLICY)
            .unwrap()
    }

    fn snapshot(&self) -> StoredRows {
        let stored = |collection: &str| {
            self.cassie
                .midge
                .scan_documents(collection)
                .unwrap()
                .into_iter()
                .map(|document| (document.id, document.payload))
                .collect()
        };
        let rollup = self.cassie.midge.list_rollups().unwrap().into_iter().next();
        StoredRows {
            source: stored(TABLE),
            children: if self.with_children {
                stored("retention_probe_child")
            } else {
                vec![]
            },
            rollup: rollup.map_or_else(Vec::new, |rollup| stored(&rollup.output_collection)),
        }
    }

    fn assert_failure_preserved(&self, before: &StoredRows, prior: &RetentionPolicyMeta) {
        assert_eq!(&self.snapshot(), before);
        assert!(!self
            .cassie
            .midge
            .has_rollup_maintenance_debt(TABLE)
            .unwrap());
        let failed = self.policy();
        assert_eq!(failed.state, RetentionPolicyState::Error);
        assert!(failed.last_error.is_some());
        assert_eq!(failed.last_enforced_ms, prior.last_enforced_ms);
        assert_eq!(failed.last_deleted_rows, prior.last_deleted_rows);
        assert_eq!(failed.last_skipped_rows, prior.last_skipped_rows);
    }

    fn assert_retry(&self) {
        let retry = self.enforce(AT, &query_controls(LOW_BUDGET)).unwrap();
        assert_eq!(retry.command(), "ENFORCE RETENTION 2");
        assert_eq!(
            self.rows("SELECT id FROM retention_probe ORDER BY id"),
            expected_ids([300])
        );
        assert_eq!(
            self.rows("SELECT id FROM retention_probe_child ORDER BY id"),
            expected_ids([3])
        );
        let rollup = self.snapshot().rollup;
        assert_eq!(rollup.len(), 1);
        assert_eq!(rollup[0].1["total"], 1);
        assert_eq!(rollup[0].1["amount_sum"], 7);
        assert!(!self
            .cassie
            .midge
            .has_rollup_maintenance_debt(TABLE)
            .unwrap());
        let policy = self.policy();
        assert_eq!(policy.state, RetentionPolicyState::Ready);
        assert_eq!((policy.last_deleted_rows, policy.last_skipped_rows), (2, 0));
    }
}

fn query_controls(max_bytes: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: max_bytes,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

fn expected_ids(ids: impl IntoIterator<Item = i64>) -> Vec<Vec<Value>> {
    ids.into_iter().map(|id| vec![Value::Int64(id)]).collect()
}

fn assert_sqlstate(failure: QueryError, state: &str) {
    assert_eq!(CassieError::from(failure).descriptor().sql_state, state);
}

type Probe = Box<dyn FnMut(usize, &QueryExecutionControls) -> Option<QueryMemoryReservation>>;

thread_local! {
    static ADMISSION_PROBE: RefCell<Option<Probe>> = RefCell::new(None);
}

struct AdmissionProbe;

impl AdmissionProbe {
    fn install(
        target: usize,
        mut observe: impl FnMut(usize, &QueryExecutionControls) -> Option<QueryMemoryReservation>
            + 'static,
    ) -> Self {
        ADMISSION_PROBE.with(|probe| {
            let prior = probe.borrow_mut().replace(Box::new(move |count, controls| {
                if target == usize::MAX || target == count {
                    observe(count, controls)
                } else {
                    None
                }
            }));
            assert!(prior.is_none());
        });
        Self
    }
}

impl Drop for AdmissionProbe {
    fn drop(&mut self) {
        ADMISSION_PROBE.with(|probe| drop(probe.borrow_mut().take()));
    }
}

pub(super) fn before_eligible_id(
    admitted: usize,
    controls: &QueryExecutionControls,
) -> Option<QueryMemoryReservation> {
    ADMISSION_PROBE.with(|probe| {
        probe
            .borrow_mut()
            .as_mut()
            .and_then(|probe| probe(admitted, controls))
    })
}

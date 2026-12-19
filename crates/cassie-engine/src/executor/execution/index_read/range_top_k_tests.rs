use cassie_runtime::cache::ExecutionMode;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

const PAGE: &str =
    "SELECT id, title FROM page_docs WHERE score >= 32 ORDER BY score, id LIMIT 2 OFFSET 1";
const TOP: &str = "SELECT id, title FROM page_docs WHERE score >= 1 ORDER BY score, id LIMIT 1";
const GUARD: Duration = Duration::from_secs(5);

type ScopedCatalogHook = Box<dyn FnOnce(&crate::catalog::Catalog)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) entries: usize,
    pub(super) fetched: usize,
    pub(super) retained_peak: usize,
}

thread_local! {
    static BEFORE_FETCH: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static BEFORE_SCHEMA: RefCell<Option<ScopedCatalogHook>> = RefCell::new(None);
    static COMPLETED: Cell<Option<Observation>> = const { Cell::new(None) };
    static FORCE_ORDINARY: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn force_ordinary() -> bool {
    FORCE_ORDINARY.get()
}

fn with_ordinary<T>(execute: impl FnOnce() -> T) -> T {
    let previous = FORCE_ORDINARY.replace(true);
    let result = execute();
    FORCE_ORDINARY.set(previous);
    result
}

pub(super) fn before_schema(catalog: &crate::catalog::Catalog) {
    if let Some(observer) = BEFORE_SCHEMA.with(|slot| slot.borrow_mut().take()) {
        observer(catalog);
    }
}

pub(super) fn before_fetch() {
    if let Some(observer) = BEFORE_FETCH.with(|slot| slot.borrow_mut().take()) {
        observer();
    }
}

pub(super) fn completed(observation: Observation) {
    COMPLETED.set(Some(observation));
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
}

impl Fixture {
    fn empty() -> Self {
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        config.limits.cf2_plan_ttl_seconds = 0;
        let cassie = Cassie::new_in_memory_with_config(config).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        Self { cassie, session }
    }

    fn new() -> Self {
        let fixture = Self::empty();
        fixture.sql("CREATE TABLE page_docs (id TEXT PRIMARY KEY, score INTEGER NOT NULL, title TEXT NOT NULL)");
        fixture.sql("CREATE INDEX page_score_id ON page_docs (score, id)");
        fixture
    }

    fn sql(&self, sql: &str) -> QueryResult {
        self.cassie.execute_sql(&self.session, sql, vec![]).unwrap()
    }

    fn ordinary(&self, query: &str) -> QueryResult {
        with_ordinary(|| self.cassie.execute_sql(&self.session, query, vec![]))
            .expect("ordinary scalar range result")
    }

    fn limited(&self, query: &str, bytes: usize) -> (Result<QueryResult, CassieError>, usize) {
        let mut limits = CassieRuntimeConfig::default().limits;
        limits.query_memory_budget_bytes = bytes;
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let result = self.cassie.execute_sql_with_controls(
            &self.session,
            query,
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        );
        (result, controls.peak_query_memory_bytes())
    }
}

fn row(id: &str, title: &str) -> [Value; 2] {
    [
        Value::String(id.to_owned()),
        Value::String(title.to_owned()),
    ]
}

#[test]
fn should_bound_an_uncovered_range_by_its_sql_page() {
    // Arrange
    let fixture = Fixture::new();
    let wide = "x".repeat(32 * 1_024);
    for i in (0..64).rev() {
        fixture.sql(&format!(
            "INSERT INTO page_docs VALUES ('d{i:03}', {i}, '{i}-{wide}')"
        ));
    }

    // Act
    // Measure the fixed pinned descriptor and retained page together before
    // choosing the exact budget used by both execution paths.
    let calibration_budget = CassieRuntimeConfig::default()
        .limits
        .query_memory_budget_bytes;
    let (result, peak) = fixture.limited(PAGE, calibration_budget);
    let selected = COMPLETED.take();
    let (below, _) = fixture.limited(PAGE, peak.checked_sub(1).expect("accounted range page"));
    let (at, _) = fixture.limited(PAGE, peak);
    let selected_at_peak = COMPLETED.take();
    let (ordinary_at_peak, _) = with_ordinary(|| fixture.limited(PAGE, peak));

    // Assert
    let result = result.expect("the full scalar range with a three-row SQL window fits");
    assert_eq!(
        selected,
        Some(Observation {
            entries: 32,
            fetched: 32,
            retained_peak: 3,
        })
    );
    assert_eq!(
        result.rows(),
        [
            row("d033", &format!("33-{wide}")),
            row("d034", &format!("34-{wide}"))
        ]
    );
    assert_eq!(result.columns()[0].type_oid, 25);
    assert_eq!(result.columns()[1].type_oid, 25);
    assert!(matches!(below, Err(CassieError::ResourceLimit(_))));
    assert_eq!(at.expect("at the measured peak").rows(), result.rows());
    assert_eq!(selected_at_peak, selected);
    assert!(
        matches!(ordinary_at_peak, Err(CassieError::ResourceLimit(_))),
        "ordinary materialization must exceed the bounded page budget of {peak} bytes"
    );
}

#[test]
fn should_apply_sql_text_order_across_the_uncovered_range() {
    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('2024-01-01T00:00:00.1Z', 1, 'point one'), ('2024-01-01T00:00:00Z', 1, 'zero'), ('2024-01-01T00:00:00.2Z', 1, 'point two'), ('outside', 0, 'out')");
    let query = "SELECT id, title FROM page_docs WHERE score >= 1 ORDER BY score, id LIMIT 2";
    let ordinary = fixture.ordinary(query);

    // Act
    let result = fixture.sql(query);
    let selected = COMPLETED.take();

    // Assert
    assert_eq!(result.rows(), ordinary.rows());
    assert_eq!(
        result.rows(),
        [
            row("2024-01-01T00:00:00Z", "zero"),
            row("2024-01-01T00:00:00.1Z", "point one")
        ]
    );
    assert_eq!(
        selected,
        Some(Observation {
            entries: 3,
            fetched: 3,
            retained_peak: 2
        })
    );
}

#[test]
fn should_keep_ambiguous_complete_peers_on_the_ordinary_scalar_range() {
    // Arrange
    let fixture = Fixture::new();
    let first = "2024-01-01T00:00:00.1Z";
    let second = "2024-01-01T00:00:00.100000Z";
    for (storage_id, id, title) in [
        ("a".to_owned(), first, format!("x|{second}|z")),
        (format!("a|{first}|x"), second, "z".to_owned()),
    ] {
        fixture
            .cassie
            .midge
            .put_document(
                "page_docs",
                Some(storage_id),
                serde_json::json!({"id": id, "score": 1, "title": title}),
            )
            .unwrap();
    }
    let ordinary = fixture.ordinary(TOP);
    let attempted = Rc::new(Cell::new(false));
    let observed = Rc::clone(&attempted);
    BEFORE_FETCH.with(|slot| {
        slot.replace(Some(Box::new(move || observed.set(true))));
    });

    // Act
    let result = fixture.sql(TOP);

    // Assert
    assert!(
        attempted.get(),
        "the actual range checked for complete peers"
    );
    assert!(COMPLETED.take().is_none());
    assert_eq!(result.row_count(), 1);
    assert_eq!(result.rows(), ordinary.rows());
}

#[test]
fn should_cancel_the_uncovered_range_before_publishing_a_page() {
    use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
    use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;

    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('a', 1, 'first'), ('b', 1, 'second')");
    let guard = query_scan_control_test_guard();
    let before = fixture.cassie.midge.query_scan_entries_for_diagnostics();
    set_query_scan_cancellation_after_entries(Some(3));

    // Act
    let canceled = fixture.cassie.execute_sql(&fixture.session, TOP, vec![]);
    let visited = fixture.cassie.midge.query_scan_entries_for_diagnostics() - before;
    drop(guard);
    let completed = COMPLETED.take();
    let retry = fixture.sql(TOP);
    let retry_observation = COMPLETED.take();

    // Assert
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(visited, 3);
    assert!(completed.is_none());
    assert_eq!(retry.rows(), [row("a", "first")]);
    assert_eq!(
        retry_observation,
        Some(Observation {
            entries: 2,
            fetched: 2,
            retained_peak: 1
        })
    );
}

#[test]
fn should_fetch_the_uncovered_payload_from_the_pinned_range_snapshot() {
    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('a', 1, 'original'), ('b', 1, 'other')");
    let (entered, captured) = mpsc::channel();
    let (release, resumed) = mpsc::channel();

    // Act
    let (original, observed) = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            BEFORE_FETCH.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    entered.send(()).unwrap();
                    resumed.recv_timeout(GUARD).unwrap();
                })));
            });
            (fixture.sql(TOP), COMPLETED.take())
        });
        captured
            .recv_timeout(GUARD)
            .expect("real index entry before point read");
        let writer = fixture.cassie.create_session("root", None);
        let changed = fixture.cassie.execute_sql(
            &writer,
            "UPDATE page_docs SET title = 'new' WHERE id = 'a'",
            vec![],
        );
        release.send(()).unwrap();
        changed.expect("independent update commits before the point read");
        reader.join().unwrap()
    });
    let fresh = fixture.sql(TOP);
    let _ = COMPLETED.take();

    // Assert
    assert_eq!(original.rows(), [row("a", "original")]);
    assert_eq!(fresh.rows(), [row("a", "new")]);
    assert_eq!(observed.expect("pinned bounded range").fetched, 2);
}

#[test]
fn should_keep_staged_payloads_on_the_ordinary_read() {
    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('a', 1, 'original')");
    fixture.sql("BEGIN");
    fixture.sql("UPDATE page_docs SET title = 'staged' WHERE id = 'a'");

    // Act
    let staged = fixture.sql(TOP);
    let bounded = COMPLETED.take();
    fixture.sql("ROLLBACK");

    // Assert
    assert_eq!(staged.rows(), [row("a", "staged")]);
    assert!(bounded.is_none());
}

#[test]
fn should_leave_nullable_keys_that_can_enter_the_page_to_the_ordinary_read() {
    // Arrange
    let fixture = Fixture::empty();
    fixture.sql("CREATE TABLE page_docs (id TEXT, score INTEGER NOT NULL, title TEXT NOT NULL)");
    fixture.sql("CREATE INDEX page_score_id ON page_docs (score, id)");
    fixture.sql("INSERT INTO page_docs VALUES ('present', 1, 'indexed'), (NULL, 1, 'nullable')");
    let query =
        "SELECT id, title FROM page_docs WHERE score >= 1 ORDER BY score, id NULLS FIRST LIMIT 1";

    // Act
    let result = fixture.sql(query);
    let bounded = COMPLETED.take();

    // Assert
    assert_eq!(
        result.rows(),
        [[Value::Null, Value::String("nullable".to_owned())]]
    );
    assert!(bounded.is_none());
}

#[test]
fn should_keep_unrepresented_predicates_on_the_ordinary_read() {
    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('a', 1, 'skip'), ('b', 2, 'keep')");
    let query =
        "SELECT id, title FROM page_docs WHERE score >= 1 AND id = 'b' ORDER BY score, id LIMIT 1";

    // Act
    let selected = fixture.sql(query);

    // Assert
    assert_eq!(selected.rows(), [row("b", "keep")]);
    assert!(COMPLETED.take().is_none());
}

#[test]
fn should_return_an_empty_page_given_limit_zero() {
    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('a', 1, 'first'), ('b', 1, 'second')");
    let query =
        "SELECT id, title FROM page_docs WHERE score >= 1 ORDER BY score, id LIMIT 0 OFFSET 1";

    // Act
    let selected = fixture.sql(query);

    // Assert
    assert_eq!(selected.row_count(), 0);
    assert_eq!(selected.columns().len(), 2);
    assert!(COMPLETED.take().is_none());
}

#[test]
fn should_decline_a_projected_type_outside_the_pinned_range_schema() {
    // Arrange
    let fixture = Fixture::new();
    fixture.sql("INSERT INTO page_docs VALUES ('a', 1, 'original')");
    let collection = fixture.cassie.midge.canonical_collection_name("page_docs");
    let modeled_change = Rc::new(Cell::new(false));
    let changed = Rc::clone(&modeled_change);
    BEFORE_SCHEMA.with(|slot| {
        slot.replace(Some(Box::new(move |catalog| {
            // Ordinary SQL ALTER cannot pass the enclosing global catalogue
            // read guard. Change only the scoped model after native capture.
            catalog.set_collection_field_type(&collection, "title", crate::types::DataType::Jsonb);
            assert_eq!(
                catalog.field_type(&collection, "title"),
                Some(crate::types::DataType::Jsonb)
            );
            changed.set(true);
        })));
    });
    let specialized_fetch = Rc::new(Cell::new(false));
    let fetched = Rc::clone(&specialized_fetch);
    BEFORE_FETCH.with(|slot| {
        slot.replace(Some(Box::new(move || fetched.set(true))));
    });

    // Act
    let result = fixture.sql(TOP);
    BEFORE_FETCH.with(|slot| slot.borrow_mut().take());

    // Assert
    assert!(modeled_change.get());
    assert!(!specialized_fetch.get());
    assert!(COMPLETED.take().is_none());
    assert_eq!(result.row_count(), 1);
}

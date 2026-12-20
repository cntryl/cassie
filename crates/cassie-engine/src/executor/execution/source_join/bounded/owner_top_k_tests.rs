use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;
use cassie_runtime::QueryResult;

const CORE: &str =
    "SELECT o.id, u.name, o.total FROM users u JOIN orders_1 o ON u.user_key = o.owner";
const QUERY: &str = "SELECT o.id, u.name, o.total FROM users u JOIN orders_1 o ON u.user_key = o.owner WHERE u.user_key = 0 ORDER BY o.id LIMIT 1";
const GUARD: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) parent_probes: usize,
    pub(super) parent_fetches: usize,
    pub(super) child_visits: usize,
    pub(super) child_fetches: usize,
    pub(super) retained_peak: usize,
    pub(super) accounted_peak: usize,
}

thread_local! {
    static BEFORE_FETCH: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static COMPLETED: Cell<Option<Observation>> = const { Cell::new(None) };
}

pub(super) fn before_child_fetch() {
    if let Some(observer) = BEFORE_FETCH.with(|slot| slot.borrow_mut().take()) {
        observer();
    }
}

pub(super) fn completed(observation: Observation) {
    COMPLETED.set(Some(observation));
}

fn get_observation() -> Option<Observation> {
    COMPLETED.take()
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
}

impl Fixture {
    fn empty() -> Self {
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        let cassie = Cassie::new_in_memory_with_config(config).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        Self { cassie, session }
    }

    fn new(user_key: &str, owner_type: &str) -> Self {
        let fixture = Self::empty();
        fixture.sql(&format!(
            "CREATE TABLE users (user_key {user_key}, name TEXT NOT NULL)"
        ));
        fixture.sql(&format!(
            "CREATE TABLE orders_1 (id TEXT PRIMARY KEY, owner {owner_type}, total INTEGER NOT NULL)"
        ));
        fixture.sql("CREATE INDEX orders_1_owner_id ON orders_1 (owner, id)");
        fixture
    }

    fn selected() -> Self {
        Self::new("INTEGER PRIMARY KEY", "INTEGER NOT NULL")
    }

    fn sql(&self, sql: &str) -> QueryResult {
        self.cassie.execute_sql(&self.session, sql, vec![]).unwrap()
    }
}

fn row(id: &str, name: &str, total: i64) -> [Value; 3] {
    [
        Value::String(id.to_owned()),
        Value::String(name.to_owned()),
        Value::Int64(total),
    ]
}

#[test]
fn should_use_sql_text_order_over_the_entire_selected_owner_prefix() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner'), (1, 'other')");
    fx.sql("INSERT INTO orders_1 VALUES ('2024-01-01T00:00:00Z',0,0), ('2024-01-01T00:00:00.000000Z',0,7), ('2024-01-01T00:00:00.1Z',0,100), ('unrelated',1,999)");
    let ordinary = format!("{CORE} WHERE u.user_key = 0 AND o.owner = 0 ORDER BY o.id LIMIT 1");
    let _ = get_observation();

    // Act
    let baseline = fx.sql(&ordinary);
    let baseline_observation = get_observation();
    let selected = fx.sql(QUERY);
    let observed = get_observation().expect("selected owner prefix");

    // Assert
    assert!(baseline_observation.is_none());
    assert_eq!(selected.rows(), baseline.rows());
    assert_eq!(selected.rows(), [row("2024-01-01T00:00:00Z", "owner", 0)]);
    assert_eq!((observed.parent_probes, observed.parent_fetches), (1, 1));
    assert_eq!((observed.child_visits, observed.child_fetches), (3, 3));
    assert_eq!(observed.retained_peak, 1);
    assert!(observed.accounted_peak > 0);
    assert!(observed.accounted_peak < 1024 * 1024);
}

#[test]
fn should_skip_the_child_cursor_for_a_missing_parent() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (1, 'other')");
    fx.sql("INSERT INTO orders_1 VALUES ('orphan', 0, 1)");
    let _ = get_observation();

    // Act
    let selected = fx.sql(QUERY);
    let observed = get_observation().expect("missing owner checked by the primary key");

    // Assert
    assert_eq!(selected.row_count(), 0);
    assert_eq!((observed.parent_probes, observed.parent_fetches), (1, 0));
    assert_eq!((observed.child_visits, observed.child_fetches), (0, 0));
    assert_eq!(observed.retained_peak, 0);
}

#[test]
fn should_preserve_join_multiplicity_for_a_nonunique_parent() {
    // Arrange
    let fx = Fixture::new("INTEGER NOT NULL", "INTEGER NOT NULL");
    fx.sql("INSERT INTO users VALUES (0, 'a'), (0, 'b')");
    fx.sql("INSERT INTO orders_1 VALUES ('selected', 0, 1)");
    let _ = get_observation();

    // Act
    let result = fx.sql(&format!(
        "{CORE} WHERE u.user_key = 0 ORDER BY o.id LIMIT 3"
    ));

    // Assert
    assert_eq!(
        result.rows(),
        [row("selected", "a", 1), row("selected", "b", 1)]
    );
    assert!(get_observation().is_none());
}

#[test]
fn should_keep_nullable_child_keys_on_the_ordinary_join_path() {
    // Arrange
    let fx = Fixture::new("INTEGER PRIMARY KEY", "INTEGER");
    fx.sql("INSERT INTO users VALUES (0, 'owner')");
    fx.sql("INSERT INTO orders_1 VALUES ('a-null', NULL, 2), ('selected', 0, 1)");
    let _ = get_observation();

    // Act
    let result = fx.sql(QUERY);

    // Assert
    assert_eq!(result.rows(), [row("selected", "owner", 1)]);
    assert!(get_observation().is_none());
}

#[test]
fn should_decline_an_index_descriptor_from_an_older_physical_owner() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner')");
    fx.sql("INSERT INTO orders_1 VALUES ('selected', 0, 1)");
    let catalog = &fx.cassie.catalog;
    let stored_index = || {
        catalog
            .list_indexes("orders_1")
            .into_iter()
            .find(|index| crate::catalog::local_name(&index.name) == "orders_1_owner_id")
            .unwrap()
    };
    let old = stored_index();
    let old_storage = fx
        .cassie
        .midge
        .get_index(&old.collection, &old.name)
        .unwrap()
        .unwrap();
    fx.sql("DROP INDEX orders_1_owner_id ON orders_1");
    fx.sql("CREATE INDEX orders_1_owner_id ON orders_1 (owner, id)");
    let replacement = stored_index();
    let replacement_storage = fx
        .cassie
        .midge
        .get_index(&replacement.collection, &replacement.name)
        .unwrap()
        .unwrap();
    assert_eq!(old.name, replacement.name);
    assert_ne!(old.catalog_oid(), replacement.catalog_oid());
    assert_ne!(old_storage.storage_id(), replacement_storage.storage_id());
    catalog.register_index(old);
    let _ = get_observation();

    // Act
    let result = fx.sql(QUERY);

    // Assert
    assert_eq!(result.rows(), [row("selected", "owner", 1)]);
    assert!(get_observation().is_none());
}

#[test]
fn should_fetch_uncovered_child_payload_from_the_cursor_snapshot() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner')");
    fx.sql("INSERT INTO orders_1 VALUES ('selected', 0, 1)");
    // Act
    let (original, observed) = pause_before_child_fetch(&fx, || {
        let writer = fx.cassie.create_session("root", None);
        fx.cassie
            .execute_sql(
                &writer,
                "UPDATE orders_1 SET total = 9 WHERE id = 'selected'",
                vec![],
            )
            .expect("independent write committed before point fetch");
    });
    let fresh = fx.sql(QUERY);

    // Assert
    assert_eq!(original.rows(), [row("selected", "owner", 1)]);
    assert_eq!(fresh.rows(), [row("selected", "owner", 9)]);
    assert_eq!(
        observed.expect("original used owner prefix").child_fetches,
        1
    );
}

#[test]
fn should_read_the_pinned_row_layout_after_a_published_storage_conversion() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner')");
    fx.sql("INSERT INTO orders_1 VALUES ('selected', 0, 1)");

    // Act
    let (original, observed) = pause_before_child_fetch(&fx, || {
        // The SQL command owns a catalog publication fence. Convert through
        // the direct adapter so actual storage metadata changes during it.
        let mode = crate::catalog::CollectionStorageMode::ColumnStore;
        let report = fx
            .cassie
            .midge
            .convert_collection_storage_mode("orders_1", mode, &mut |_| Ok(()))
            .unwrap()
            .expect("publish a physical layout conversion");
        assert_eq!(report.rows, 1);
        assert!(fx
            .cassie
            .midge
            .collection_uses_column_store("orders_1")
            .unwrap());
    });

    // Assert
    assert_eq!(original.rows(), [row("selected", "owner", 1)]);
    assert_eq!(
        observed.expect("original used owner prefix").child_fetches,
        1
    );
}

#[test]
fn should_bound_retention_by_limit_across_the_entire_owner_prefix() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner'), (1, 'unrelated')");
    for index in (0..16).rev() {
        fx.sql(&format!(
            "INSERT INTO orders_1 VALUES ('selected-{index:02}', 0, {index})"
        ));
    }
    let query = format!("{CORE} WHERE u.user_key = 0 ORDER BY o.id LIMIT 2");

    // Act
    let before = fx.sql(&query);
    let before_visits = get_observation().expect("indexed owner route");
    for index in 0..16 {
        fx.sql(&format!(
            "INSERT INTO orders_1 VALUES ('elsewhere-{index:02}', 1, {index})"
        ));
    }
    let after = fx.sql(&query);
    let after_visits = get_observation().expect("indexed owner route");

    // Assert
    let expected = [
        row("selected-00", "owner", 0),
        row("selected-01", "owner", 1),
    ];
    assert_eq!(before.rows(), expected);
    assert_eq!(after.rows(), expected);
    for visits in [before_visits, after_visits] {
        assert_eq!(visits.parent_probes, 1);
        assert_eq!(visits.child_visits, 16);
        assert_eq!(visits.child_fetches, 16);
        assert_eq!(visits.retained_peak, 2);
    }
}

#[test]
fn should_keep_staged_payloads_on_the_ordinary_join_path() {
    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner')");
    fx.sql("INSERT INTO orders_1 VALUES ('selected', 0, 1)");

    // Act
    for (update, expected) in [
        (
            "UPDATE users SET name = 'pending' WHERE user_key = 0",
            row("selected", "pending", 1),
        ),
        (
            "UPDATE orders_1 SET total = 9 WHERE id = 'selected'",
            row("selected", "owner", 9),
        ),
    ] {
        fx.sql("BEGIN");
        fx.sql(update);
        let result = fx.sql(QUERY);
        let observation = get_observation();
        fx.sql("ROLLBACK");

        // Assert
        assert_eq!(result.rows(), [expected]);
        assert!(observation.is_none());
    }
}

#[test]
fn should_cancel_a_late_owner_cursor_entry_before_returning_rows() {
    use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
    use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;

    // Arrange
    let fx = Fixture::selected();
    fx.sql("INSERT INTO users VALUES (0, 'owner')");
    fx.sql("INSERT INTO orders_1 VALUES ('first', 0, 1), ('later', 0, 2)");
    let before = fx.cassie.runtime.snapshot().joins.executions;
    let control = query_scan_control_test_guard();
    // Parent entry + fetch, first child entry + fetch, second child entry.
    set_query_scan_cancellation_after_entries(Some(5));

    // Act
    let failure = fx
        .cassie
        .execute_sql(&fx.session, QUERY, vec![])
        .unwrap_err();
    drop(control);
    let after = fx.cassie.runtime.snapshot().joins.executions;
    let failed_observation = get_observation();
    let retried = fx.sql(QUERY);
    let retried_observation = get_observation();

    // Assert
    assert!(matches!(
        failure,
        cassie_runtime::CassieError::QueryCanceled
    ));
    assert_eq!(after, before);
    assert!(failed_observation.is_none());
    assert_eq!(retried.rows(), [row("first", "owner", 1)]);
    assert_eq!(
        retried_observation
            .expect("healthy indexed retry")
            .child_visits,
        2
    );
}

const TIE_CORE: &str = "SELECT o.id FROM users u JOIN tie_orders o ON u.user_key = o.owner";
const TIE_FIRST: &str = "2024-01-01T00:00:00Z";
const TIE_SECOND: &str = "2024-01-01T00:00:00.000000Z";
const LATER_TIE_FIRST: &str = "2024-01-01T00:00:00.1Z";
const LATER_TIE_SECOND: &str = "2024-01-01T00:00:00.100000Z";

#[test]
fn should_preserve_the_ordinary_page_winner_when_complete_sort_keys_tie() {
    // Arrange
    let fx = complete_tie_fixture(TIE_FIRST, TIE_SECOND);
    let baseline = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 AND o.owner = 0 ORDER BY o.id LIMIT 1"
    ));
    let visited = watch_candidate();

    // Act
    let selected = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 ORDER BY o.id LIMIT 1"
    ));
    let observation = get_observation();

    // Assert
    assert!(visited.get(), "the indexed attempt reached the tied prefix");
    assert!(observation.is_none(), "the bounded attempt did not publish");
    assert_eq!(baseline.rows(), [[Value::String(TIE_FIRST.to_owned())]]);
    assert_eq!(selected.rows(), baseline.rows());
}

#[test]
fn should_preserve_ordinary_order_of_retained_complete_sort_ties() {
    // Arrange
    let fx = complete_tie_fixture(TIE_FIRST, TIE_SECOND);
    let baseline = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 AND o.owner = 0 ORDER BY o.id LIMIT 2"
    ));
    let visited = watch_candidate();

    // Act
    let selected = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 ORDER BY o.id LIMIT 2"
    ));
    let observation = get_observation();

    // Assert
    assert!(visited.get());
    assert!(observation.is_none());
    assert_eq!(
        baseline.rows(),
        [
            [Value::String(TIE_FIRST.to_owned())],
            [Value::String(TIE_SECOND.to_owned())],
        ]
    );
    assert_eq!(selected.rows(), baseline.rows());
}

#[test]
fn should_preserve_the_ordinary_winner_when_a_better_row_splits_a_retained_tie() {
    // Arrange
    let fx = complete_tie_fixture(LATER_TIE_FIRST, LATER_TIE_SECOND);
    let first = insert_earlier_comparator_key(&fx);
    let baseline = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 AND o.owner = 0 ORDER BY o.id LIMIT 2"
    ));
    let visited = watch_candidate();

    // Act
    let selected = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 ORDER BY o.id LIMIT 2"
    ));
    let observation = get_observation();

    // Assert
    assert!(visited.get());
    assert!(observation.is_none());
    assert_eq!(
        baseline.rows(),
        [
            [Value::String(first.to_owned())],
            [Value::String(LATER_TIE_FIRST.to_owned())],
        ]
    );
    assert_eq!(selected.rows(), baseline.rows());
}

#[test]
fn should_keep_the_indexed_page_when_complete_sort_ties_are_displaced() {
    // Arrange
    let fx = complete_tie_fixture(LATER_TIE_FIRST, LATER_TIE_SECOND);
    let first = insert_earlier_comparator_key(&fx);
    let baseline = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 AND o.owner = 0 ORDER BY o.id LIMIT 1"
    ));

    // Act
    let selected = fx.sql(&format!(
        "{TIE_CORE} WHERE u.user_key = 0 ORDER BY o.id LIMIT 1"
    ));
    let observation = get_observation().expect("the tied candidates missed the output");

    // Assert
    assert_eq!(baseline.rows(), [[Value::String(first.to_owned())]]);
    assert_eq!(selected.rows(), baseline.rows());
    assert_eq!(observation.child_visits, 3);
    assert_eq!(observation.retained_peak, 1);
}

fn insert_earlier_comparator_key(fx: &Fixture) -> &'static str {
    // Whole seconds sort last as raw TEXT. Widening to six fractional
    // digits sorts zero ahead of either spelling of one tenth of a second.
    let first = TIE_FIRST;
    fx.sql(&format!(
        "INSERT INTO tie_orders VALUES ('other', '{first}', 0, 'suffix')"
    ));
    first
}

fn complete_tie_fixture(first: &str, second: &str) -> Fixture {
    let fx = Fixture::empty();
    fx.sql("CREATE TABLE users (user_key INTEGER PRIMARY KEY)");
    fx.sql("INSERT INTO users VALUES (0)");
    fx.sql("CREATE TABLE tie_orders (prefix TEXT, id TEXT PRIMARY KEY, owner INTEGER NOT NULL, suffix TEXT)");
    fx.sql("CREATE INDEX tie_orders_owner_id ON tie_orders (owner, id)");
    // The base scan visits "a" before "a|...". The scalar prefix instead
    // visits the fixed-width TEXT first. Both whole-row tie strings are equal.
    for (id, payload) in [
        (
            "a".to_owned(),
            serde_json::json!({
                "prefix": "x", "id": first, "owner": 0, "suffix": format!("y|{second}|0|z"),
            }),
        ),
        (
            format!("a|x|{first}|0"),
            serde_json::json!({
                "prefix": "y", "id": second, "owner": 0, "suffix": "z",
            }),
        ),
    ] {
        fx.cassie
            .midge
            .put_document("tie_orders", Some(id), payload)
            .unwrap();
    }
    fx
}

fn watch_candidate() -> Rc<Cell<bool>> {
    let visited = Rc::new(Cell::new(false));
    let observer = Rc::clone(&visited);
    BEFORE_FETCH.with(|slot| {
        assert!(slot
            .replace(Some(Box::new(move || observer.set(true))))
            .is_none());
    });
    visited
}

fn pause_before_child_fetch(
    fx: &Fixture,
    while_paused: impl FnOnce(),
) -> (QueryResult, Option<Observation>) {
    let (entered, captured) = mpsc::channel();
    let (release, resumed) = mpsc::channel();
    std::thread::scope(|scope| {
        let read = scope.spawn(|| {
            BEFORE_FETCH.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    entered.send(()).unwrap();
                    resumed.recv_timeout(GUARD).unwrap();
                })))
            });
            let result = fx.sql(QUERY);
            (result, get_observation())
        });
        captured
            .recv_timeout(GUARD)
            .expect("real child index entry before point decode");
        while_paused();
        release.send(()).unwrap();
        read.join().unwrap()
    })
}

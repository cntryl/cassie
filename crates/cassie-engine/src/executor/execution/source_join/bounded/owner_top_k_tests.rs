use std::cell::{Cell, RefCell};
use std::sync::mpsc;
use std::time::Duration;

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::executor::QueryResult;
use crate::types::Value;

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
    fn new(user_key: &str, owner_type: &str) -> Self {
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        let cassie = Cassie::new_in_memory_with_config(config).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        let fixture = Self { cassie, session };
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
    let old = catalog.get_index("orders_1", "orders_1_owner_id").unwrap();
    fx.sql("DROP INDEX orders_1_owner_id ON orders_1");
    fx.sql("CREATE INDEX orders_1_owner_id ON orders_1 (owner, id)");
    let replacement = catalog.get_index("orders_1", "orders_1_owner_id").unwrap();
    assert_ne!(old.storage_id(), replacement.storage_id());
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

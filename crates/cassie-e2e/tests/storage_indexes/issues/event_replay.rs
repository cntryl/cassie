//! What a replayed batch of events leaves behind in dependents and in the
//! record of its source.

use crate::support_sql::{canonical_test_collection, new_in_memory_cassie};
use cassie::app::{Cassie, CassieSession, ProjectionReplayBatch, ProjectionReplayEvent};
use cassie::types::Value;
use serde_json::json;

const ORDERS: &str = "CREATE TABLE orders \
     (id INT PRIMARY KEY, g TEXT, qty INT CHECK (qty > 0), at TIMESTAMP)";
const FIRST_ORDER: &str = "INSERT INTO orders VALUES (1, 'a', 5, '2026-01-01T01:00:00Z')";

/// A started server state with the table `orders`.
struct Orders {
    cassie: Cassie,
    session: CassieSession,
    table: String,
}

impl Orders {
    fn new(statements: &[&str]) -> Self {
        let cassie = new_in_memory_cassie().expect("in-memory fixture");
        cassie.startup().expect("fixture startup");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(&session, ORDERS, vec![])
            .expect("create the table");
        let orders = Self {
            session,
            table: canonical_test_collection(&cassie, "orders"),
            cassie,
        };
        for sql in statements {
            orders.rows(sql);
        }
        orders
    }

    fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }

    /// Replays one order into `projection`, which may be a short table name.
    /// Returns the number of applied events or the error.
    fn replay(&self, projection: &str, source: &str, id: i64, qty: i64) -> Result<u64, String> {
        let order = json!({"id": id, "g": "a", "qty": qty, "at": "2026-01-01T02:00:00Z"});
        let batch = ProjectionReplayBatch {
            projection: projection.to_owned(),
            source_identity: source.to_owned(),
            batch_id: format!("batch-{id}"),
            lag: 0,
            events: vec![ProjectionReplayEvent {
                event_id: format!("event-{id}"),
                checkpoint: format!("checkpoint-{id}"),
                position: None,
                document_id: format!("order-{id}"),
                payload: Some(order),
            }],
        };
        self.cassie
            .replay_projection_batch(batch)
            .map(|report| report.applied_event_count)
            .map_err(|error| error.to_string())
    }

    fn checkpoint(&self) -> Option<String> {
        let metadata = self.cassie.catalog.get_projection_metadata(&self.table)?;
        metadata.source_checkpoint
    }

    fn row_count(&self) -> Option<u64> {
        let stats = self.cassie.catalog.get_cardinality_stats(&self.table)?;
        Some(stats.row_count)
    }

    fn rollup_refreshes(&self) -> u64 {
        self.cassie.metrics()["rollups"]["refreshes"]
            .as_u64()
            .expect("rollup counter")
    }
}

/// Refs #2542.
#[test]
fn should_mark_a_materialized_projection_stale_after_an_event_replay() {
    // Arrange
    let orders = Orders::new(&[
        FIRST_ORDER,
        "CREATE MATERIALIZED PROJECTION totals AS SELECT g, qty FROM orders",
    ]);
    let freshness = "SELECT freshness FROM pg_catalog.pg_projection_operations \
         WHERE projection_name LIKE '%totals'";
    let before = orders.rows(freshness);

    // Act
    let applied = orders.replay(&orders.table, "orders-stream", 2, 7);

    // Assert
    assert_eq!(applied, Ok(1));
    assert_eq!(before, [[Value::String("fresh".to_owned())]]);
    assert_eq!(
        orders.rows(freshness),
        [[Value::String("stale".to_owned())]],
        "the projection reads a table that a replay changed"
    );
}

/// Refs #2542.
#[test]
fn should_count_the_rows_that_an_event_replay_added() {
    // Arrange
    let orders = Orders::new(&[FIRST_ORDER]);
    let before = orders.row_count();

    // Act
    let applied = orders.replay(&orders.table, "orders-stream", 2, 7);

    // Assert
    assert_eq!((before, applied), (Some(1), Ok(1)));
    assert_eq!(
        orders.row_count(),
        Some(2),
        "rows of the table in the catalog"
    );
}

/// Refs #2542.
#[test]
fn should_refresh_a_rollup_when_a_replay_names_the_table_without_its_database() {
    // Arrange
    let orders = Orders::new(&[
        FIRST_ORDER,
        "CREATE ROLLUP daily ON orders USING time_bucket('1 day', at) \
         GROUP BY g AGGREGATES SUM(qty) AS total",
    ]);
    let before = orders.rollup_refreshes();

    // Act
    let applied = orders.replay("orders", "orders-stream", 2, 7);

    // Assert
    assert_eq!(applied, Ok(1));
    assert_eq!(
        orders.rollup_refreshes() - before,
        1,
        "refreshes of the rollup by the replay"
    );
}

/// Refs #2542.
#[test]
fn should_keep_one_record_of_a_table_that_a_replay_names_without_its_database() {
    // Arrange
    let orders = Orders::new(&[]);
    let before = orders.checkpoint();

    // Act
    let applied = orders.replay("orders", "orders-stream", 2, 7);

    // Assert
    assert_eq!((before, applied), (None, Ok(1)));
    assert_eq!(
        orders.checkpoint(),
        Some("checkpoint-2".to_owned()),
        "checkpoint of the table under its full name"
    );
}

/// Refs #2543.
#[test]
fn should_not_bind_a_table_to_the_source_of_a_refused_batch() {
    // Arrange
    let orders = Orders::new(&[]);
    let refused = orders.replay(&orders.table, "orders-tset", 1, 0);

    // Act
    let applied = orders.replay(&orders.table, "orders-test", 2, 7);

    // Assert
    assert!(refused.is_err(), "qty = 0 violates the CHECK constraint");
    assert_eq!(applied, Ok(1), "no event of the first source was applied");
}

/// Refs #2542.
#[test]
fn should_count_the_rows_that_an_event_replay_removed() {
    // Arrange
    let orders = Orders::new(&[FIRST_ORDER]);
    let added = orders.replay(&orders.table, "orders-stream", 2, 7);
    let removal = ProjectionReplayBatch {
        projection: orders.table.clone(),
        source_identity: "orders-stream".to_owned(),
        batch_id: "batch-removal".to_owned(),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: "event-removal".to_owned(),
            checkpoint: "checkpoint-removal".to_owned(),
            position: None,
            document_id: "order-2".to_owned(),
            payload: None,
        }],
    };

    // Act
    let removed = orders.cassie.replay_projection_batch(removal);

    // Assert
    assert_eq!(added, Ok(1));
    assert!(removed.is_ok(), "{:?}", removed.err());
    assert_eq!(
        orders.row_count(),
        Some(1),
        "rows of the table in the catalog"
    );
}

/// Refs #2542.
#[test]
fn should_refresh_a_rollup_when_a_replay_names_the_table_with_its_schema_only() {
    // Arrange
    let orders = Orders::new(&[
        FIRST_ORDER,
        "CREATE ROLLUP daily ON orders USING time_bucket('1 day', at) \
         GROUP BY g AGGREGATES SUM(qty) AS total",
    ]);
    let before = orders.rollup_refreshes();

    // Act
    let applied = orders.replay("public.orders", "orders-stream", 2, 7);

    // Assert
    assert_eq!(applied, Ok(1));
    assert_eq!(
        orders.rollup_refreshes() - before,
        1,
        "refreshes of the rollup by the replay"
    );
    assert_eq!(
        orders.rows(
            "SELECT count(*) FROM pg_catalog.pg_projection_checkpoints \
             WHERE collection LIKE '%orders'"
        ),
        [[Value::Int64(1)]],
        "records of the table"
    );
}

/// Refs #2542.
#[test]
fn should_keep_a_projection_stale_after_a_replay_across_a_restart() {
    // Arrange
    let path = crate::support_sql::data_dir("replay-stale-restart");
    let open = || {
        let cassie = crate::support_sql::new_local_cassie(&path).expect("local fixture");
        cassie.startup().expect("fixture startup");
        let session = cassie.create_session("tester", None);
        Orders {
            table: "postgres.public.orders".to_owned(),
            session,
            cassie,
        }
    };
    let orders = open();
    orders.rows(ORDERS);
    orders.rows(FIRST_ORDER);
    orders.rows("CREATE MATERIALIZED PROJECTION totals AS SELECT g, qty FROM orders");
    let applied = orders.replay(&orders.table, "orders-stream", 2, 7);
    drop(orders);

    // Act
    let restarted = open();
    let state = restarted.rows("SELECT state FROM pg_catalog.pg_materialized_projections");

    // Assert
    assert_eq!(applied, Ok(1));
    assert_eq!(state, [[Value::String("stale".to_owned())]]);
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2543. The refused batch stays visible.
#[test]
fn should_list_a_refused_first_batch_as_failed() {
    // Arrange
    let orders = Orders::new(&[]);

    // Act
    let refused = orders.replay(&orders.table, "orders-tset", 1, 0);
    let listed = orders.rows(
        "SELECT freshness, replay_batch_id, last_error <> '' \
         FROM pg_catalog.pg_projection_checkpoints WHERE collection LIKE '%orders'",
    );

    // Assert
    assert!(refused.is_err(), "qty = 0 violates the CHECK constraint");
    assert_eq!(
        listed,
        [[
            Value::String("failed".to_owned()),
            Value::String("batch-1".to_owned()),
            Value::Bool(true),
        ]]
    );
}

/// Refs #2753. An engine that is not started checks replayed rows as well.
#[test]
fn should_refuse_a_null_of_a_not_null_column_before_the_startup() {
    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-replay-null-{}", uuid::Uuid::new_v4()));
    let started = Cassie::new_with_data_dir(&path).expect("local fixture");
    started.startup().expect("fixture startup");
    let session = started.create_session("tester", None);
    for sql in [
        "CREATE TABLE sales (id INT PRIMARY KEY, at TIMESTAMP NOT NULL, g TEXT NOT NULL, \
         qty INT NOT NULL)",
        "CREATE INDEX sales_at ON sales USING time_series (at) \
         WITH (bucket_width = '1 day', partition_by = g)",
        "CREATE ROLLUP daily ON sales USING time_bucket('1 day', at) \
         GROUP BY g AGGREGATES COUNT(*) AS n, SUM(qty) AS total",
    ] {
        started.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let projection = canonical_test_collection(&started, "sales");
    started.shutdown();
    drop(started);
    let cassie = Cassie::new_with_data_dir(&path).expect("reopened fixture");
    let batch = |id: u32, qty: serde_json::Value| ProjectionReplayBatch {
        projection: projection.clone(),
        source_identity: "sales-stream".to_owned(),
        batch_id: format!("batch-{id}"),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: format!("event-{id}"),
            checkpoint: format!("checkpoint-{id}"),
            position: Some(u64::from(id)),
            document_id: format!("sale-{id}"),
            payload: Some(json!({"id": id, "at": "2026-01-01T01:00:00Z", "g": "a", "qty": qty})),
        }],
    };

    // Act
    let refused = cassie.replay_projection_batch(batch(1, serde_json::Value::Null));
    let applied = cassie.replay_projection_batch(batch(2, json!(5)));
    cassie.shutdown();
    drop(cassie);
    std::fs::remove_dir_all(path).expect("remove the fixture");

    // Assert
    let refusal = refused.err().map(|error| error.to_string());
    assert!(
        refusal.as_ref().is_some_and(|error| error.contains("qty")),
        "{refusal:?}"
    );
    assert!(applied.is_ok(), "{:?}", applied.err());
}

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

//! A memory store that has no space left.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

const STORE_BYTES: usize = 32 * 1024 * 1024;
const BATCH_ROWS: usize = 500;
/// Rows of 200 bytes and more: eight times the size of the store.
const MOST_BATCHES: usize = 8 * STORE_BYTES / (200 * BATCH_ROWS);

struct SmallStore {
    cassie: Cassie,
    session: CassieSession,
}

impl SmallStore {
    fn new() -> Self {
        let mut config =
            crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
        config.storage_memory_budget_bytes = Some(STORE_BYTES);
        config.limits.query_timeout_ms = 3_000;
        let cassie = Cassie::new_in_memory_with_config(config).expect("open Cassie");
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("root", None);
        let store = Self { cassie, session };
        for sql in [
            "CREATE TABLE filled (id INT PRIMARY KEY, g INT, body TEXT)",
            "CREATE INDEX filled_g ON filled (g)",
        ] {
            store.execute(sql).expect(sql);
        }
        store
    }

    fn execute(&self, sql: &str) -> Result<(), CassieError> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .map(|_| ())
    }

    /// Adds rows until a batch fails, and returns its error.
    fn fill(&self) -> CassieError {
        for batch in 0..MOST_BATCHES {
            let insert = format!(
                "INSERT INTO filled SELECT x, x % 7, repeat('x', 200) \
                 FROM generate_series({}, {}) AS s(x)",
                batch * BATCH_ROWS + 1,
                (batch + 1) * BATCH_ROWS
            );
            if let Err(error) = self.execute(&insert) {
                return error;
            }
        }
        panic!("a store of {STORE_BYTES} bytes took {MOST_BATCHES} batches");
    }
}

/// Refs #2094.
#[test]
fn should_refuse_a_write_that_finds_the_memory_store_full() {
    // Arrange
    let store = SmallStore::new();

    // Act
    let error = store.fill();

    // Assert
    assert!(
        !matches!(error, CassieError::DeadlineExceeded),
        "the write waited until the query timeout: {error}"
    );
}

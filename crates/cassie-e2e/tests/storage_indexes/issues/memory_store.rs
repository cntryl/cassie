//! A memory store that has no space left.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use cntryl_midge::{TransactionMode, WriteOptions};
use std::sync::mpsc;
use std::time::Duration;

const STORE_BYTES: usize = 32 * 1024 * 1024;
const BATCH_ROWS: usize = 500;
/// Rows of 200 bytes and more: eight times the size of the store.
const MOST_BATCHES: usize = 8 * STORE_BYTES / (200 * BATCH_ROWS);
const VALUE_BYTES: usize = 200_000;
/// Only ends a test that hangs. A refused restore answers within milliseconds.
const HANG_GUARD: Duration = Duration::from_secs(10);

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

/// Writes past every limit but the one of the store.
fn fill_with_raw_values(cassie: &Cassie) {
    for value in 0..8 * STORE_BYTES / VALUE_BYTES {
        let mut tx = cassie
            .midge
            .database_tx("postgres", TransactionMode::ReadWrite)
            .expect("open a transaction");
        tx.put(
            format!("filler{value}").into_bytes(),
            vec![1; VALUE_BYTES],
            None,
        )
        .expect("stage a value");
        if tx.commit(WriteOptions::buffered()).is_err() {
            return;
        }
    }
    panic!("a store of {STORE_BYTES} bytes did not fill up");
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
    assert!(
        error.to_string().to_lowercase().contains("memory"),
        "the error does not name the memory limit: {error}"
    );
}

/// Refs #2094.
#[test]
fn should_keep_reading_after_the_memory_store_is_full() {
    // Arrange
    let store = SmallStore::new();
    let _refused = store.fill();

    // Act
    let row = store
        .cassie
        .execute_sql(&store.session, "SELECT id FROM filled WHERE id = 1", vec![])
        .map(|result| result.rows().to_vec());

    // Assert
    assert_eq!(
        row.map_err(|error| error.to_string()),
        Ok(vec![vec![cassie::types::Value::Int64(1)]])
    );
}

/// Memory storage has no flush to wait for, but the restore tries again for more than a minute.
/// It keeps its data in that time, so writes to other databases are refused as well.
/// Found in the review of #2453.
#[test]
fn should_refuse_a_restore_that_finds_the_memory_store_full() {
    // Arrange
    let source = SmallStore::new();
    source
        .execute("INSERT INTO filled VALUES (1, 1, 'row')")
        .expect("source row");
    let mut backup = source
        .cassie
        .begin_database_backup("postgres")
        .expect("begin the backup");
    let mut image = Vec::new();
    while let Some(chunk) = backup.next_chunk().expect("read the backup") {
        image.extend_from_slice(&chunk);
    }
    let target = SmallStore::new();
    let mut restore = target
        .cassie
        .begin_database_restore("copy")
        .expect("begin the restore");
    fill_with_raw_values(&target.cassie);
    let (sender, answer) = mpsc::channel();

    // Act
    std::thread::spawn(move || {
        let outcome = restore.push_chunk(&image).and_then(|()| restore.finish());
        let _ = sender.send(outcome.is_err());
    });
    let refused = answer.recv_timeout(HANG_GUARD);

    // Assert
    assert_eq!(refused, Ok(true), "the restore must end with an error");
}

/// `CREATE DATABASE` waits ten seconds for the full store and does not look at the timeout.
/// Found in the review of #2453.
#[test]
fn should_end_create_database_at_the_statement_timeout_on_a_full_memory_store() {
    // Arrange
    let store = SmallStore::new();
    fill_with_raw_values(&store.cassie);
    let session = store.cassie.create_session("root", None);
    store
        .cassie
        .execute_sql(&session, "SET statement_timeout = '500ms'", vec![])
        .expect("set the timeout");
    let (sender, answer) = mpsc::channel();

    // Act
    std::thread::spawn(move || {
        let outcome = store
            .cassie
            .execute_sql(&session, "CREATE DATABASE shop", vec![]);
        let _ = sender.send(outcome.is_err());
    });
    let refused = answer.recv_timeout(HANG_GUARD / 2);

    // Assert
    assert_eq!(refused, Ok(true), "the statement must end with an error");
}

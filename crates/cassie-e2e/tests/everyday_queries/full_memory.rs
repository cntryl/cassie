//! Memory storage that has run out of room.

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::CassieError;

#[test]
fn should_stay_readable_after_reporting_that_memory_storage_is_full() {
    // Arrange
    let config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(32 * 1024 * 1024),
        storage_memtable_size_bytes: Some(1024 * 1024),
        ..CassieRuntimeConfig::default()
    };
    let cassie = Cassie::new_in_memory_with_config(config).expect("fixture");
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, Vec::new());
    run("CREATE TABLE items (id BIGINT PRIMARY KEY, body TEXT NOT NULL)").expect("table");
    let insert = |batch: i64| {
        run(&format!(
            "INSERT INTO items SELECT i, repeat('x', 1000) FROM generate_series({}, {}) AS s(i)",
            batch * 100,
            batch * 100 + 99
        ))
    };

    // Act
    let (stored, error) = (0..100)
        .find_map(|batch| insert(batch).err().map(|error| (batch * 100, error)))
        .expect("two MiB cannot hold ten MiB");

    // Assert
    assert!(matches!(error, CassieError::ResourceLimit(_)), "{error}");
    let message = error.to_string();
    assert!(
        message.contains("memory storage is full")
            && message.contains("CASSIE_STORAGE_MEMTABLE_SIZE_BYTES"),
        "{message}"
    );
    let count = run("SELECT count(*) FROM items").expect("still readable");
    assert_eq!(count.rows(), [[Value::Int64(stored)]]);
}

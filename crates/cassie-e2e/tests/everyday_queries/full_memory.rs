//! Memory storage that has run out of room.

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::CassieError;

/// Stores 100 kB rows until storage refuses one. Returns the refusal and how
/// many rows were stored before it.
fn fill(config: &CassieRuntimeConfig) -> (Cassie, i64, CassieError) {
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("fixture");
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, Vec::new());
    run("CREATE TABLE items (id BIGINT PRIMARY KEY, body TEXT NOT NULL)").expect("table");
    let (stored, error) = (0..400)
        .find_map(|id| {
            run(&format!(
                "INSERT INTO items VALUES ({id}, repeat('x', 100000))"
            ))
            .err()
            .map(|error| (id, error))
        })
        .expect("the fixture's limit is below 40 MB");
    drop(session);
    (cassie, stored, error)
}

#[test]
fn should_stay_readable_after_reporting_that_memory_storage_is_full() {
    // Arrange
    let config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(32 * 1024 * 1024),
        storage_memtable_size_bytes: Some(1024 * 1024),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let (cassie, stored, error) = fill(&config);

    // Assert
    assert!(matches!(error, CassieError::ResourceLimit(_)), "{error}");
    let message = error.to_string();
    assert!(message.contains("memory storage is full"), "{message}");
    let session = cassie.create_session("tester", None);
    let count = cassie
        .execute_sql(&session, "SELECT count(*) FROM items", Vec::new())
        .expect("still readable");
    assert_eq!(count.rows(), [[Value::Int64(stored)]]);
}

#[test]
fn should_name_a_setting_that_gives_full_memory_storage_more_room() {
    // Arrange
    let small_memtable = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(32 * 1024 * 1024),
        storage_memtable_size_bytes: Some(1024 * 1024),
        ..CassieRuntimeConfig::default()
    };
    let small_budget = CassieRuntimeConfig {
        storage_memtable_size_bytes: None,
        ..small_memtable.clone()
    };

    // Act
    let messages = [&small_memtable, &small_budget].map(|config| fill(config).2.to_string());

    // Assert
    let [memtable, budget] = &messages;
    assert!(
        memtable.contains("raise CASSIE_STORAGE_MEMTABLE_SIZE_BYTES (now 1048576)"),
        "{memtable}"
    );
    assert!(
        budget.contains("raise CASSIE_STORAGE_MEMORY_BUDGET_BYTES (now 33554432)"),
        "{budget}"
    );
}

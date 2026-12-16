//! Memory-mode database churn stays below the native write limit (#1910).
//!
//! Midge memory storage never flushes: a long-lived family keeps one node for
//! every distinct key it has held, even after the key is deleted or expires.
//! Database churn must therefore not leave per-operation or per-plan keys in
//! the shared schema and Temp families.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie_storage::adapter::StorageFamily;

const MEMTABLE_BYTES: usize = 128 << 10;

fn fixture() -> Cassie {
    let config = CassieRuntimeConfig {
        password: crate::support_sql::test_root_password().to_owned(),
        storage_memory_budget_bytes: Some(32 << 20),
        storage_memtable_size_bytes: Some(MEMTABLE_BYTES),
        ..CassieRuntimeConfig::default()
    };
    let cassie = Cassie::new_in_memory_with_config(config).unwrap();
    cassie.startup().unwrap();
    cassie
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<(), String> {
    cassie
        .execute_sql(session, sql, vec![])
        .map(|_| ())
        .map_err(|error| format!("{sql}: {error}"))
}

fn churn_database(cassie: &Cassie, admin: &CassieSession) -> Result<(), String> {
    run(cassie, admin, "CREATE DATABASE churn_reused")?;
    run(cassie, admin, "DROP DATABASE churn_reused")
}

fn churn_used_database(cassie: &Cassie, admin: &CassieSession) -> Result<(), String> {
    run(cassie, admin, "CREATE DATABASE churn_reused")?;
    let session = cassie.create_session("root", Some("churn_reused".to_owned()));
    for sql in [
        "CREATE TABLE t (id TEXT PRIMARY KEY, body TEXT NOT NULL)",
        "CREATE INDEX t_body ON t (body)",
        "INSERT INTO t VALUES ('k0', 'v0')",
        "SELECT body FROM t WHERE id = 'k0'",
        "SELECT body FROM t WHERE id = 'k0'",
        "SELECT table_name FROM information_schema.tables",
        "SELECT table_name FROM information_schema.tables",
        "DROP TABLE t",
    ] {
        run(cassie, &session, sql)?;
    }
    drop(session);
    // The dropped table's deferred cleanup must finish before the database can go.
    cassie
        .run_deferred_schema_cleanup_for_diagnostics()
        .map_err(|error| error.to_string())?;
    run(cassie, admin, "DROP DATABASE churn_reused")
}

fn churn(
    cassie: &Cassie,
    cycles: usize,
    cycle: impl Fn(&Cassie, &CassieSession) -> Result<(), String>,
) -> Result<(), String> {
    let admin = cassie.create_session("root", Some("postgres".to_owned()));
    (0..cycles)
        .try_for_each(|n| cycle(cassie, &admin).map_err(|error| format!("cycle {n}: {error}")))
}

fn memtable_bytes(cassie: &Cassie) -> usize {
    cassie
        .midge
        .native_memory_diagnostics()
        .unwrap()
        .runtime
        .total_memtable_bytes
}

#[test]
fn should_keep_repeated_database_churn_below_the_memory_mode_write_limit() {
    // Arrange
    let cassie = fixture();

    // Act
    let churned = churn(&cassie, 1_500, churn_database);

    // Assert
    assert_eq!(churned, Ok(()));
    assert!(memtable_bytes(&cassie) < 2 * MEMTABLE_BYTES);
}

#[test]
fn should_keep_repeated_used_database_churn_below_the_memory_mode_write_limit() {
    // Arrange
    let cassie = fixture();

    // Act
    let churned = churn(&cassie, 300, churn_used_database);

    // Assert
    assert_eq!(churned, Ok(()));
    assert!(memtable_bytes(&cassie) < 2 * MEMTABLE_BYTES);
}

#[test]
fn should_leave_no_plan_cache_entries_in_memory_mode_temp_storage() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("root", Some("postgres".to_owned()));
    run(
        &cassie,
        &session,
        "CREATE TABLE cached (id INT PRIMARY KEY)",
    )
    .unwrap();

    // Act
    for _ in 0..3 {
        run(&cassie, &session, "SELECT id FROM cached WHERE id = 1").unwrap();
    }

    // Assert
    let temp = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Temp, b"")
        .unwrap();
    assert!(temp.is_empty(), "{temp:?}");
}

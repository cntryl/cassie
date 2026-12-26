//! Typed literals as column defaults that have to survive a restart and a backup.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

const CREATE: &str = "CREATE TABLE dd (id INT PRIMARY KEY, d DATE DEFAULT DATE '2026-01-01')";
const ALTER: &str = "ALTER TABLE dd ADD COLUMN ts TIMESTAMP \
                     DEFAULT TIMESTAMP '2026-01-01 10:00:00'";
const INSERT: &str = "INSERT INTO dd (id) VALUES (1)";
const READ: &str = "SELECT d::text, ts::text FROM dd";

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    match cassie.execute_sql(session, sql, vec![]) {
        Ok(result) => result.rows().to_vec(),
        Err(error) => panic!("{sql}: {error}"),
    }
}

fn defaults() -> Vec<Vec<Value>> {
    vec![vec![
        Value::String("2026-01-01".to_owned()),
        Value::String("2026-01-01 10:00:00".to_owned()),
    ]]
}

/// Refs #2007.
#[test]
fn should_keep_typed_literal_defaults_after_a_restart() {
    // Arrange
    let path = crate::support_sql::data_dir("typed_defaults_restart");
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    {
        let cassie =
            Cassie::new_with_data_dir_and_config(&path, config.clone()).expect("local server");
        cassie.startup().expect("server startup");
        let session = cassie.create_session("root", None);
        run(&cassie, &session, CREATE);
        run(&cassie, &session, ALTER);
    }

    // Act
    let rows = {
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("reopen");
        cassie.startup().expect("server startup");
        let session = cassie.create_session("root", None);
        run(&cassie, &session, INSERT);
        run(&cassie, &session, READ)
    };

    // Assert
    assert_eq!(rows, defaults());
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2007.
#[test]
fn should_keep_typed_literal_defaults_in_a_restored_backup() {
    // Arrange
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory server");
    cassie.startup().expect("server startup");
    let admin = cassie.create_session("root", None);
    run(&cassie, &admin, "CREATE DATABASE source");
    let source = cassie.create_session("root", Some("source".to_owned()));
    run(&cassie, &source, CREATE);
    run(&cassie, &source, ALTER);

    // Act
    let mut backup = cassie.begin_database_backup("source").expect("backup");
    let mut restore = cassie.begin_database_restore("copy").expect("restore");
    while let Some(chunk) = backup.next_chunk().expect("backup chunk") {
        restore.push_chunk(&chunk).expect("restored chunk");
    }
    restore.finish().expect("complete image");
    let copy = cassie.create_session("root", Some("copy".to_owned()));
    run(&cassie, &copy, INSERT);
    let rows = run(&cassie, &copy, READ);

    // Assert
    assert_eq!(rows, defaults());
}

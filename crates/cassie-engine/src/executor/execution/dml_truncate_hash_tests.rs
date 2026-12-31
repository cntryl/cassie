//! Truncation must reset the base for subsequent deferred hash maintenance.

use crate::app::{Cassie, CassieSession, ProjectionHashRepairOwner};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_storage::adapter::set_projection_hash_maintenance_failure_point;

struct LocalDataDir(std::path::PathBuf);

impl Drop for LocalDataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(path: &LocalDataDir) -> (Cassie, CassieSession, String, ProjectionHashRepairOwner) {
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&path.0, CassieRuntimeConfig::default())
            .unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("projector", None);
    for sql in [
        "CREATE TABLE truncate_hashes (id INT PRIMARY KEY, value INT)",
        "INSERT INTO truncate_hashes VALUES (1, 10)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let collection = cassie.midge.canonical_collection_name("truncate_hashes");
    let mut repair = cassie.begin_deferred_projection_hash_repair().unwrap();
    repair.advance().unwrap();
    cassie
        .execute_sql(&session, "UPDATE truncate_hashes SET value = 11", vec![])
        .unwrap();
    assert!(cassie
        .midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
    (cassie, session, collection, repair)
}

impl LocalDataDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("cassie-truncate-hashes-{}", uuid::Uuid::new_v4())))
    }
}

/// Refs #1630
#[test]
fn should_rebase_hashes_after_a_committed_truncate() {
    // Arrange
    let path = LocalDataDir::new();
    let (cassie, session, collection, mut repair) = fixture(&path);
    for sql in ["BEGIN", "TRUNCATE truncate_hashes", "ROLLBACK"] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    assert!(cassie
        .midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());

    // Act
    cassie
        .execute_sql(&session, "TRUNCATE truncate_hashes", vec![])
        .unwrap();
    let old_debt = cassie
        .midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap();
    let stored = cassie
        .midge
        .projection_metadata(&collection)
        .unwrap()
        .unwrap();
    let cached = cassie.catalog.get_projection_metadata(&collection).unwrap();
    for sql in [
        "INSERT INTO truncate_hashes VALUES (2, 20)",
        "UPDATE truncate_hashes SET value = 21",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    repair.advance().unwrap();

    // Assert
    assert!(!old_debt);
    for metadata in [stored, cached] {
        assert_eq!(metadata.hashes.root.state.as_str(), "empty");
        assert!(metadata.hashes.root.digest.is_none());
        assert_eq!(metadata.hashes.rows.row_count, 0);
    }
    let root = cassie.midge.root_hash(&collection).unwrap().unwrap();
    assert_eq!(root.row_count, 1);
    assert!(!cassie
        .midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

/// Refs #1630
#[test]
fn should_keep_a_truncate_valid_when_hash_repair_finishes_before_commit() {
    // Arrange
    let path = LocalDataDir::new();
    let (cassie, session, collection, mut repair) = fixture(&path);
    for sql in [
        "BEGIN",
        "TRUNCATE truncate_hashes",
        "INSERT INTO truncate_hashes VALUES (2, 20)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    repair.advance().unwrap();
    let previous_root = cassie.midge.root_hash(&collection).unwrap().unwrap();

    // Act
    cassie.execute_sql(&session, "COMMIT", vec![]).unwrap();
    let rows = cassie
        .execute_sql(&session, "SELECT id, value FROM truncate_hashes", vec![])
        .unwrap();

    // Assert
    assert_eq!(rows.rows(), &[vec![Value::Int64(2), Value::Int64(20)]]);
    let root = cassie.midge.root_hash(&collection).unwrap().unwrap();
    assert_eq!(root.row_count, 1);
    assert_ne!(previous_root.digest, root.digest);
    assert!(!cassie
        .midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}

/// The row count of a table whose last insert left a hash marker, after
/// `statements` in one transaction. `None` while a marker is still pending.
fn count_after(statements: &[&str]) -> Option<u64> {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("writer", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    run("CREATE TABLE counted (id INT PRIMARY KEY, extra TEXT)");
    run("INSERT INTO counted SELECT g FROM generate_series(1, 537) AS s(g)");
    let collection = cassie.midge.canonical_collection_name("counted");
    let is_pending = || {
        let midge = &cassie.midge;
        midge
            .has_projection_hash_maintenance_debt(&collection)
            .unwrap()
    };
    set_projection_hash_maintenance_failure_point(true);
    run("INSERT INTO counted VALUES (1000)");
    set_projection_hash_maintenance_failure_point(false);
    assert!(is_pending());
    run("BEGIN");
    for sql in statements {
        run(sql);
    }
    run("COMMIT");
    let metadata = cassie.midge.projection_metadata(&collection).unwrap();
    (!is_pending()).then(|| metadata.unwrap().hashes.rows.row_count)
}

/// A schema change in a transaction does not know the rows of an earlier write
/// whose hashes failed.
#[test]
fn should_count_the_rows_of_a_failed_refresh_after_a_transaction() {
    // Arrange
    let delete = "DELETE FROM counted WHERE id <= 9";
    let add = "ALTER TABLE counted ADD COLUMN y TEXT";
    let cases = [
        (vec![delete], 529),
        (vec![add], 538),
        (
            vec!["ALTER TABLE counted ADD COLUMN y TEXT DEFAULT 'q'"],
            538,
        ),
        (vec!["ALTER TABLE counted DROP COLUMN extra"], 538),
        (
            vec!["ALTER TABLE counted RENAME COLUMN extra TO other"],
            538,
        ),
        (vec!["ALTER TABLE counted SET ACCESS METHOD columnar"], 538),
        (vec![delete, add], 529),
        (vec![add, delete], 529),
        (vec![add, "ALTER TABLE counted DROP COLUMN extra"], 538),
        (
            vec![delete, "ALTER TABLE counted SET ACCESS METHOD columnar"],
            529,
        ),
    ];

    // Act
    let counts: Vec<_> = cases
        .iter()
        .map(|(statements, _)| (statements, count_after(statements)))
        .collect();

    // Assert
    let expected: Vec<_> = cases
        .iter()
        .map(|(statements, rows)| (statements, Some(*rows)))
        .collect();
    assert_eq!(counts, expected);
}

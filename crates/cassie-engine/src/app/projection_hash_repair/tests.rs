use super::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_storage::adapter::observe_native_commits;
use std::path::PathBuf;

struct LocalDataDir(PathBuf);

impl LocalDataDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("cassie-deferred-hashes-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for LocalDataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Refs #1630
#[test]
fn should_acknowledge_rows_and_checkpoint_before_local_hash_repair() {
    // Arrange
    let path = LocalDataDir::new();
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&path.0, CassieRuntimeConfig::default())
            .expect("open local storage");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("projector", None);
    for sql in [
        "CREATE TABLE deferred_source (id INT PRIMARY KEY, value INT)",
        "CREATE TABLE deferred_checkpoint (position INT)",
        "INSERT INTO deferred_source VALUES (1, 10)",
        "INSERT INTO deferred_checkpoint VALUES (0)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let source = cassie.midge.canonical_collection_name("deferred_source");
    let checkpoint = cassie
        .midge
        .canonical_collection_name("deferred_checkpoint");
    assert!(cassie.midge.root_hash(&source).unwrap().is_some());
    let mut repair = cassie
        .begin_deferred_projection_hash_repair()
        .expect("local server owns deferred repair");
    assert!(cassie.begin_deferred_projection_hash_repair().is_none());
    repair.advance().expect("visit current debt");
    for sql in [
        "BEGIN",
        "INSERT INTO deferred_source VALUES (2, 20)",
        "UPDATE deferred_checkpoint SET position = 1",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }

    // Act
    let (committed, native) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
    committed.expect("acknowledge buffered rows and checkpoint");
    let rows = cassie
        .execute_sql(
            &session,
            "SELECT value FROM deferred_source ORDER BY id",
            vec![],
        )
        .unwrap();
    let position = cassie
        .execute_sql(&session, "SELECT position FROM deferred_checkpoint", vec![])
        .unwrap();

    // Assert
    assert_eq!(native.attempted, 1, "{native:?}");
    assert_eq!(native.primary_buffered_attempts, 1);
    assert_eq!(native.hash_maintenance_attempts, 0);
    assert_eq!(
        rows.rows(),
        &[vec![Value::Int64(10)], vec![Value::Int64(20)]]
    );
    assert_eq!(position.rows(), &[vec![Value::Int64(1)]]);
    assert!(repair.has_work());
    for collection in [&source, &checkpoint] {
        assert!(cassie.midge.root_hash(collection).unwrap().is_none());
        assert!(cassie
            .midge
            .has_projection_hash_maintenance_debt(collection)
            .unwrap());
        assert!(cassie
            .midge
            .projection_manifest_snapshot(collection, true)
            .is_err());
        let metadata = cassie.catalog.get_projection_metadata(collection).unwrap();
        assert_eq!(metadata.hashes.root.state.as_str(), "incomplete");
        assert!(metadata.hashes.root.digest.is_none());
    }
    repair.advance().expect("repair the requested page");
    assert_eq!(
        cassie.midge.root_hash(&source).unwrap().unwrap().row_count,
        2
    );
    assert_eq!(
        cassie
            .midge
            .root_hash(&checkpoint)
            .unwrap()
            .unwrap()
            .row_count,
        1
    );
    assert!(!repair.has_work());
}

/// Refs #1630
#[test]
fn should_defer_autocommit_hashes_only_while_a_local_repair_owner_is_active() {
    // Arrange
    let path = LocalDataDir::new();
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&path.0, CassieRuntimeConfig::default())
            .expect("open local storage");
    assert!(cassie.begin_deferred_projection_hash_repair().is_none());
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("projector", None);
    let collection = cassie
        .midge
        .canonical_collection_name("deferred_autocommit");
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE deferred_autocommit (value INT)",
            vec![],
        )
        .unwrap();
    let mut repair = cassie
        .begin_deferred_projection_hash_repair()
        .expect("local repair owner");
    repair.advance().unwrap();

    // Act
    let (first, deferred) = observe_native_commits(|| {
        cassie.execute_sql(
            &session,
            "INSERT INTO deferred_autocommit VALUES (1)",
            vec![],
        )
    });
    first.unwrap();
    let root_before_shutdown = cassie.midge.root_hash(&collection).unwrap();
    drop(repair);
    let (second, inline) = observe_native_commits(|| {
        cassie.execute_sql(
            &session,
            "INSERT INTO deferred_autocommit VALUES (2)",
            vec![],
        )
    });
    second.unwrap();

    // Assert
    assert!(root_before_shutdown.is_none());
    assert_eq!(deferred.attempted, 1, "{deferred:?}");
    assert_eq!(deferred.primary_buffered_attempts, 1);
    assert_eq!(inline.hash_maintenance_attempts, 1);
    let root = cassie.midge.root_hash(&collection).unwrap().unwrap();
    assert_eq!(root.row_count, 2);
    assert!(cassie.begin_deferred_projection_hash_repair().is_some());
}

/// Refs #1630
#[test]
fn should_resweep_writes_behind_a_pending_hash_debt_cursor() {
    // Arrange
    let path = LocalDataDir::new();
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&path.0, CassieRuntimeConfig::default())
            .expect("open local storage");
    cassie.startup().unwrap();
    let session = cassie.create_session("projector", None);
    let mut repair = cassie.begin_deferred_projection_hash_repair().unwrap();
    for ordinal in 0..=super::DEBT_PAGE_SIZE {
        let table = format!("deferred_page_{ordinal}");
        cassie
            .execute_sql(
                &session,
                &format!("CREATE TABLE {table} (value INT)"),
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(&session, &format!("INSERT INTO {table} VALUES (1)"), vec![])
            .unwrap();
    }
    let first = cassie.midge.canonical_collection_name("deferred_page_0");
    let last = cassie
        .midge
        .canonical_collection_name(&format!("deferred_page_{}", super::DEBT_PAGE_SIZE));

    // Act
    repair.advance().unwrap();
    let first_while_paged = cassie.midge.root_hash(&first).unwrap();
    let last_while_paged = cassie.midge.root_hash(&last).unwrap();
    cassie
        .execute_sql(&session, "INSERT INTO deferred_page_0 VALUES (2)", vec![])
        .unwrap();
    repair.advance().unwrap();
    let first_after_continuation = cassie.midge.root_hash(&first).unwrap();
    let last_after_continuation = cassie.midge.root_hash(&last).unwrap();
    let scheduled_resweep = repair.has_work();
    repair.advance().unwrap();

    // Assert
    assert_eq!(first_while_paged.unwrap().row_count, 1);
    assert!(last_while_paged.is_none());
    assert!(first_after_continuation.is_none());
    assert_eq!(last_after_continuation.unwrap().row_count, 1);
    assert!(scheduled_resweep);
    assert_eq!(
        cassie.midge.root_hash(&first).unwrap().unwrap().row_count,
        2
    );
    assert!(!repair.has_work());
}

/// Refs #1630
#[test]
fn should_account_for_plain_sql_before_releasing_its_commit_write_gate() {
    use crate::catalog::CollectionCardinalityStats;

    // Arrange
    let path = LocalDataDir::new();
    let cassie =
        Cassie::new_local_with_data_dir_and_config(&path.0, CassieRuntimeConfig::default())
            .expect("open local storage");
    cassie.startup().unwrap();
    let session = cassie.create_session("projector", None);
    let collection = cassie.midge.canonical_collection_name("deferred_receipt");
    for sql in [
        "CREATE TABLE deferred_receipt (value INT)",
        "INSERT INTO deferred_receipt VALUES (1)",
        "BEGIN",
        "INSERT INTO deferred_receipt VALUES (2)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    cassie.catalog.set_cardinality_stats(
        &collection,
        CollectionCardinalityStats {
            row_count: 1,
            ..CollectionCardinalityStats::default()
        },
    );
    let mut repair = cassie.begin_deferred_projection_hash_repair().unwrap();
    repair.advance().unwrap();
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    let collections = std::slice::from_ref(&collection);

    // Act
    let _catalog = cassie.catalog_publication.read();
    let (committed, count_under_gate) = cassie.midge.with_collection_gates(collections, || {
        let committed = cassie
            .apply_staged_write_batches_under_commit_gates(
                &session,
                Some(&controls),
                None,
                collections,
            )
            .unwrap();
        let count = cassie
            .catalog
            .get_cardinality_stats(&collection)
            .unwrap()
            .row_count;
        (committed, count)
    });

    // Assert
    assert!(!committed.needs_post_commit_work());
    assert_eq!(count_under_gate, 2);
    assert!(repair.has_work());
    assert!(cassie.midge.root_hash(&collection).unwrap().is_none());
}

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use cassie_storage::adapter::observe_native_commits;

fn sql_fixture() -> (Cassie, crate::app::CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_timeout_ms = 120_000;
    let cassie = Cassie::new_in_memory_with_config(config).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("projector", None);
    for sql in [
        "CREATE TABLE replay_sql_data (value INT)",
        "CREATE TABLE replay_sql_checkpoint (position INT)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    (cassie, session)
}

fn execute(cassie: &Cassie, session: &crate::app::CassieSession, sql: &str) {
    cassie.execute_sql(session, sql, vec![]).unwrap();
}

#[test]
fn should_acknowledge_default_local_row_writes_without_sync_maintenance() {
    for explicit in [false, true] {
        // Arrange
        let (cassie, session) = sql_fixture();
        if explicit {
            execute(&cassie, &session, "BEGIN");
        }

        // Act
        let (result, observed) = observe_native_commits(|| {
            let result =
                cassie.execute_sql(&session, "INSERT INTO replay_sql_data VALUES (7)", vec![]);
            if explicit {
                result?;
                cassie.execute_sql(&session, "COMMIT", vec![])
            } else {
                result
            }
        });
        result.unwrap();
        let source = cassie.midge.canonical_collection_name("replay_sql_data");
        let rows = cassie
            .execute_sql(&session, "SELECT value FROM replay_sql_data", vec![])
            .unwrap();
        let root = cassie.midge.root_hash(&source).unwrap().expect("live root");

        // Assert
        assert!(
            observed.primary_buffered_attempts > 0,
            "explicit={explicit}: {observed:?}"
        );
        assert_eq!(
            observed.local_sync_attempts, 0,
            "explicit={explicit}: {observed:?}"
        );
        assert_eq!(rows.rows(), &[vec![crate::types::Value::Int64(7)]]);
        assert_eq!(root.row_count, 1);
    }
}

#[test]
fn should_retire_eager_hash_debt_in_the_buffered_sql_publication() {
    for mode in ["default", "replayable"] {
        // Arrange
        let (cassie, session) = sql_fixture();
        for sql in [
            "INSERT INTO replay_sql_data VALUES (1)",
            "INSERT INTO replay_sql_checkpoint VALUES (0)",
            "BEGIN",
            &format!("SET LOCAL cassie.projection_write_mode = '{mode}'"),
            "INSERT INTO replay_sql_data VALUES (2)",
            "UPDATE replay_sql_checkpoint SET position = 1",
        ] {
            execute(&cassie, &session, sql);
        }

        // Act
        let (commit, observed) =
            observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
        commit.unwrap();

        // Assert
        assert_eq!(
            observed.hash_maintenance_attempts, 10,
            "{mode}: {observed:?}"
        );
        assert_eq!(
            observed.column_maintenance_attempts, 2,
            "{mode}: {observed:?}"
        );
        assert_eq!(
            observed.primary_buffered_attempts, 1,
            "{mode}: {observed:?}"
        );
        assert_eq!(observed.local_sync_attempts, 0, "{mode}: {observed:?}");
        for (table, column, expected) in [
            ("replay_sql_data", "value", vec![1, 2]),
            ("replay_sql_checkpoint", "position", vec![1]),
        ] {
            let rows = cassie
                .execute_sql(
                    &session,
                    &format!("SELECT {column} FROM {table} ORDER BY {column}"),
                    vec![],
                )
                .unwrap();
            let expected_rows = expected
                .iter()
                .map(|&value| vec![crate::types::Value::Int64(value)])
                .collect::<Vec<_>>();
            assert_eq!(rows.rows(), expected_rows, "{mode}: {table}");
            assert_eager_manifest(&cassie, table, expected.len());
        }
    }
}

fn assert_eager_manifest(cassie: &Cassie, table: &str, expected_rows: usize) {
    let source = cassie.midge.canonical_collection_name(table);
    let manifest = cassie
        .midge
        .projection_manifest_snapshot(&source, true)
        .unwrap();
    let documents = cassie.midge.scan_documents(&source).unwrap();
    let root = manifest.root.expect("current root");

    assert_eq!(root.row_count, expected_rows as u64, "{table}");
    assert_eq!(
        root.built_generation,
        cassie.midge.collection_generation(&source).unwrap()
    );
    assert_eq!(manifest.rows.len(), expected_rows, "{table}");
    assert_eq!(manifest.ranges.len(), 1, "{table}");
    assert_eq!(manifest.ranges[0].row_count, root.row_count, "{table}");
    assert_eq!(manifest.metadata.hashes.root.digest, Some(root.digest));
    assert_eq!(manifest.metadata.hashes.rows.row_count, root.row_count);
    assert_eq!(
        manifest.metadata.hashes.ranges.range_count,
        root.range_count
    );
    for row in manifest.rows {
        let document = documents
            .iter()
            .find(|document| document.id == row.row_id)
            .unwrap();
        let expected = cassie
            .midge
            .compute_expected_row_hash(&source, &document.id, &document.payload)
            .unwrap();
        assert_eq!(row.digest, expected.digest, "{table}");
    }
}

#[test]
fn should_retain_hash_debt_when_combined_metadata_publication_fails() {
    for mode in ["default", "replayable"] {
        // Arrange
        let (cassie, session) = sql_fixture();
        execute(&cassie, &session, "INSERT INTO replay_sql_data VALUES (1)");
        execute(&cassie, &session, "BEGIN");
        execute(
            &cassie,
            &session,
            &format!("SET LOCAL cassie.projection_write_mode = '{mode}'"),
        );
        execute(&cassie, &session, "INSERT INTO replay_sql_data VALUES (2)");
        cassie_storage::adapter::set_projection_metadata_persistence_failure_point(true);

        // Act
        execute(&cassie, &session, "COMMIT");
        let source = cassie.midge.canonical_collection_name("replay_sql_data");
        let root_after_failure = cassie.midge.root_hash(&source).unwrap();
        let debt_after_failure = cassie
            .midge
            .has_projection_hash_maintenance_debt(&source)
            .unwrap();
        cassie.midge.retry_maintenance_debt().unwrap();
        let repaired = cassie
            .midge
            .projection_manifest_snapshot(&source, true)
            .unwrap();

        // Assert
        assert!(debt_after_failure, "{mode}");
        assert!(root_after_failure.is_none(), "{mode}");
        let root = repaired.root.expect("repaired root");
        assert_eq!(root.row_count, 2);
        assert_eq!(repaired.metadata.hashes.root.digest, Some(root.digest));
        assert!(!cassie
            .midge
            .has_projection_hash_maintenance_debt(&source)
            .unwrap());
    }
}

#[test]
fn should_repair_replayable_hashes_after_a_row_batch_failure() {
    // Arrange
    let (cassie, session) = sql_fixture();
    execute(&cassie, &session, "INSERT INTO replay_sql_data VALUES (1)");
    execute(&cassie, &session, "BEGIN");
    execute(
        &cassie,
        &session,
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
    );
    execute(&cassie, &session, "INSERT INTO replay_sql_data VALUES (2)");
    cassie_storage::adapter::set_projection_output_failure_point(Some(
        cassie_storage::adapter::ProjectionOutputFailurePoint::AfterRowBatches,
    ));

    // Act
    execute(&cassie, &session, "COMMIT");
    let source = cassie.midge.canonical_collection_name("replay_sql_data");
    let pending = cassie
        .midge
        .has_projection_hash_maintenance_debt(&source)
        .unwrap();
    let root = cassie.midge.root_hash(&source).unwrap();
    cassie.midge.retry_maintenance_debt().unwrap();
    let repaired = cassie
        .midge
        .projection_manifest_snapshot(&source, true)
        .unwrap();

    // Assert
    assert!(pending);
    assert!(root.is_none());
    assert_eq!(repaired.root.unwrap().row_count, 2);
    assert!(!cassie
        .midge
        .has_projection_hash_maintenance_debt(&source)
        .unwrap());
}

#[test]
fn should_quarantine_remaining_sql_maintenance_after_unknown_hash_publication() {
    for after_success in [false, true] {
        // Arrange
        let path =
            std::env::temp_dir().join(format!("cassie-hash-unknown-sql-{}", uuid::Uuid::new_v4()));
        let cassie =
            Cassie::new_local_with_data_dir_and_config(&path, CassieRuntimeConfig::default())
                .unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("projector", None);
        for sql in [
            "CREATE TABLE unknown_sql_source (tenant TEXT,event_at TEXT)",
            "CREATE ROLLUP unknown_sql_rollup ON unknown_sql_source USING time_bucket('1 hour',event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total",
            "BEGIN",
            "SET LOCAL cassie.projection_write_mode = 'replayable'",
            "INSERT INTO unknown_sql_source VALUES ('a','2026-01-01T12:00:00Z')",
        ] { execute(&cassie, &session, sql); }
        let boundary = std::sync::Arc::new(std::sync::Mutex::new(None));
        let record = std::sync::Arc::clone(&boundary);
        let midge = std::sync::Arc::clone(&cassie.midge);
        cassie
            .midge
            .set_replayable_hash_publication_hook_for_test(Box::new(move || {
                *record.lock().unwrap() =
                    Some(midge.native_commit_attempts_at_test_boundary().unwrap());
                if after_success {
                    cassie_storage::adapter::inject_native_commit_unknown_after_success();
                } else {
                    cassie_storage::adapter::inject_native_commit_unknown_before_commit();
                }
            }));

        // Act
        let (commit, observation) =
            observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
        let quarantined = cassie.midge.check_storage_recovery_required().is_err();
        let attempted_before_final = boundary.lock().unwrap().expect("hash publication reached");
        let source = cassie.midge.canonical_collection_name("unknown_sql_source");
        drop(session);
        drop(cassie);
        let reopened = cassie_storage::adapter::Midge::new_local_short_lease_for_test(
            &path,
            "postgres",
            std::time::Duration::from_secs(2),
        )
        .unwrap();

        // Assert
        commit.unwrap();
        assert!(quarantined);
        assert_eq!(
            observation.attempted,
            attempted_before_final + u64::from(after_success)
        );
        assert_eq!(observation.empty_rollup_cleanup_skips, 0);
        assert_eq!(
            reopened
                .has_projection_hash_maintenance_debt(&source)
                .unwrap(),
            !after_success,
        );
        let manifest = reopened.projection_manifest_snapshot(&source, true);
        if after_success {
            let manifest = manifest.expect("terminal hash publication committed");
            let root = manifest.root.expect("current root after reopen");
            assert_eq!(root.row_count, 1);
            assert_eq!(manifest.metadata.hashes.root.digest, Some(root.digest));
        } else {
            assert!(manifest.is_err(), "unpublished hash still requires repair");
            reopened.retry_maintenance_debt().unwrap();
            let manifest = reopened
                .projection_manifest_snapshot(&source, true)
                .unwrap();
            assert_eq!(manifest.root.expect("repaired root").row_count, 1);
        }
        assert!(reopened.has_rollup_maintenance_debt(&source).unwrap());
    }
}

#[test]
fn should_skip_absent_rollup_cleanup_only_for_effective_buffered_sql_commits() {
    for mode in ["default", "replayable", "mixed_sequence"] {
        // Arrange
        let (cassie, session) = sql_fixture();
        if mode == "mixed_sequence" {
            execute(&cassie, &session, "CREATE SEQUENCE rollup_policy_sequence");
        }
        execute(&cassie, &session, "BEGIN");
        if mode != "default" {
            let declared = if mode == "mixed_sequence" {
                "replayable"
            } else {
                mode
            };
            execute(
                &cassie,
                &session,
                &format!("SET LOCAL cassie.projection_write_mode = '{declared}'"),
            );
        }
        if mode == "mixed_sequence" {
            execute(
                &cassie,
                &session,
                "SELECT nextval('rollup_policy_sequence')",
            );
        }
        execute(&cassie, &session, "INSERT INTO replay_sql_data VALUES (7)");
        execute(
            &cassie,
            &session,
            "INSERT INTO replay_sql_checkpoint VALUES (1)",
        );

        // Act
        let (result, observed) =
            observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));

        // Assert
        result.unwrap();
        assert_eq!(
            observed.empty_rollup_cleanup_skips, 2,
            "{mode}: {observed:?}"
        );
        assert!(observed.primary_buffered_attempts > 0);
        assert_eq!(observed.local_sync_attempts, 0);
    }
}

#[test]
fn should_buffer_transactional_copy_with_checkpoint() {
    for mixed in [false, true] {
        // Arrange
        let (cassie, session) = sql_fixture();
        if mixed {
            execute(&cassie, &session, "CREATE SEQUENCE copy_policy_sequence");
        }
        execute(&cassie, &session, "BEGIN");
        execute(
            &cassie,
            &session,
            "SET LOCAL cassie.projection_write_mode = 'replayable'",
        );
        if mixed {
            execute(&cassie, &session, "SELECT nextval('copy_policy_sequence')");
        }
        let copy = crate::sql::ast::CopyStatement {
            table: "replay_sql_data".into(),
            columns: vec![],
            format: crate::sql::ast::CopyFormat::Csv,
            header: false,
        };
        cassie.copy_from_csv_stdin(&session, &copy, b"7\n").unwrap();
        execute(
            &cassie,
            &session,
            "INSERT INTO replay_sql_checkpoint VALUES (1)",
        );

        // Act
        let (commit, observed) =
            observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
        let rows = cassie
            .execute_sql(&session, "SELECT value FROM replay_sql_data", vec![])
            .unwrap();
        let checkpoint = cassie
            .execute_sql(
                &session,
                "SELECT position FROM replay_sql_checkpoint",
                vec![],
            )
            .unwrap();

        // Assert
        commit.unwrap();
        assert_eq!(observed.empty_rollup_cleanup_skips, 2);
        assert!(observed.primary_buffered_attempts > 0);
        assert_eq!(observed.local_sync_attempts, 0);
        assert_eq!(rows.rows(), &[vec![crate::types::Value::Int64(7)]]);
        assert_eq!(checkpoint.rows(), &[vec![crate::types::Value::Int64(1)]]);
    }
}

#[test]
fn should_refresh_existing_rollup_before_replayable_commit_returns() {
    // Arrange
    let (cassie, session) = sql_fixture();
    for sql in [
        "CREATE TABLE replay_rollup_source (tenant TEXT,event_at TEXT,amount INT)",
        "CREATE ROLLUP replay_rollup ON replay_rollup_source USING time_bucket('1 hour',event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total",
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        "INSERT INTO replay_rollup_source VALUES ('a','2026-01-01T12:00:00Z',1)",
        "INSERT INTO replay_sql_checkpoint VALUES (1)",
    ] {
        execute(&cassie, &session, sql);
    }

    // Act
    execute(&cassie, &session, "COMMIT");
    let source = cassie
        .midge
        .canonical_collection_name("replay_rollup_source");
    let generation = cassie.midge.collection_generation(&source).unwrap();
    let rollup = cassie.catalog.get_rollup("replay_rollup").expect("rollup");
    let rows = cassie
        .execute_sql(
            &session,
            "SELECT tenant, COUNT(*) FROM replay_rollup_source GROUP BY tenant",
            vec![],
        )
        .unwrap();

    // Assert
    assert!(rollup.is_fresh(generation));
    assert!(!cassie.midge.has_rollup_maintenance_debt(&source).unwrap());
    assert_eq!(
        rows.rows(),
        &[vec![
            crate::types::Value::String("a".into()),
            crate::types::Value::Int64(1)
        ]]
    );
}

#[test]
fn should_keep_failed_rollup_debt_until_its_repair_succeeds() {
    // Arrange
    let (cassie, session) = sql_fixture();
    for sql in [
        "CREATE TABLE failed_rollup_source (tenant TEXT,event_at TEXT,amount INT)",
        "CREATE ROLLUP failed_rollup ON failed_rollup_source USING time_bucket('1 hour',event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total",
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        "INSERT INTO failed_rollup_source VALUES ('a','2026-01-01T12:00:00Z',1)",
    ] {
        execute(&cassie, &session, sql);
    }
    cassie_storage::adapter::set_rollup_maintenance_failure_point(true);

    // Act
    execute(&cassie, &session, "COMMIT");
    let source = cassie
        .midge
        .canonical_collection_name("failed_rollup_source");
    let pending = cassie.midge.has_rollup_maintenance_debt(&source).unwrap();
    let before_repair = cassie
        .execute_sql(
            &session,
            "SELECT tenant, COUNT(*) FROM failed_rollup_source GROUP BY tenant",
            vec![],
        )
        .unwrap();
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    crate::executor::refresh_rollups_for_source_external(&cassie, &source, &controls).unwrap();

    // Assert
    assert!(pending);
    assert_eq!(
        before_repair.rows(),
        &[vec![
            crate::types::Value::String("a".into()),
            crate::types::Value::Int64(1)
        ]]
    );
    assert!(!cassie.midge.has_rollup_maintenance_debt(&source).unwrap());
}

#[test]
fn should_use_buffered_wal_for_declared_sql_projection_transaction() {
    // Arrange
    let (cassie, session) = sql_fixture();
    execute(&cassie, &session, "BEGIN");
    execute(
        &cassie,
        &session,
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
    );
    execute(
        &cassie,
        &session,
        "INSERT INTO replay_sql_data (value) VALUES (7)",
    );
    execute(
        &cassie,
        &session,
        "INSERT INTO replay_sql_checkpoint (position) VALUES (1)",
    );

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));

    // Assert
    result.unwrap();
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts > 0);
    assert_eq!(writes.best_effort_attempts, 0);
    assert_eq!(
        cassie
            .execute_sql(&session, "SELECT value FROM replay_sql_data", vec![])
            .unwrap()
            .rows()
            .len(),
        1
    );
    assert_eq!(
        cassie
            .execute_sql(
                &session,
                "SELECT position FROM replay_sql_checkpoint",
                vec![]
            )
            .unwrap()
            .rows()
            .len(),
        1
    );
}

#[test]
fn should_use_buffered_wal_for_mixed_projection_transaction() {
    // Arrange
    let (cassie, session) = sql_fixture();
    execute(&cassie, &session, "BEGIN");
    execute(
        &cassie,
        &session,
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
    );
    execute(
        &cassie,
        &session,
        "CREATE TABLE replay_sql_mixed (value INT)",
    );
    execute(
        &cassie,
        &session,
        "INSERT INTO replay_sql_data (value) VALUES (7)",
    );

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));

    // Assert
    result.unwrap();
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert_eq!(writes.local_sync_attempts, 0);
    assert!(writes.primary_buffered_attempts > 0);
    assert_eq!(writes.best_effort_attempts, 0);
}

#[test]
fn should_keep_buffered_wal_after_setval_without_currval_assignment() {
    // Arrange
    let (cassie, session) = sql_fixture();
    for sql in [
        "CREATE SEQUENCE replay_sql_setval_sequence",
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        "SELECT setval('replay_sql_setval_sequence', 42, false)",
        "INSERT INTO replay_sql_data (value) VALUES (7)",
        "INSERT INTO replay_sql_checkpoint (position) VALUES (1)",
    ] {
        execute(&cassie, &session, sql);
    }

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
    let currval = cassie.execute_sql(
        &session,
        "SELECT currval('replay_sql_setval_sequence')",
        vec![],
    );
    let next = cassie.execute_sql(
        &session,
        "SELECT nextval('replay_sql_setval_sequence')",
        vec![],
    );

    // Assert
    result.unwrap();
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts > 0);
    assert!(
        currval.is_err(),
        "setval(..., false) must not assign currval"
    );
    assert_eq!(next.unwrap().rows()[0][0], crate::types::Value::Int64(42));
}

#[test]
fn should_restore_default_policy_after_savepoint_rollback() {
    // Arrange
    let (cassie, session) = sql_fixture();
    execute(&cassie, &session, "BEGIN");
    execute(&cassie, &session, "SAVEPOINT before_mode");
    execute(
        &cassie,
        &session,
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
    );
    execute(&cassie, &session, "ROLLBACK TO SAVEPOINT before_mode");
    execute(
        &cassie,
        &session,
        "INSERT INTO replay_sql_data (value) VALUES (7)",
    );

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));

    // Assert
    result.unwrap();
    assert_eq!(writes.local_sync_attempts, 0);
    assert!(writes.primary_buffered_attempts > 0);
}

#[test]
fn should_retain_sequence_effect_classification_after_savepoint_rollback() {
    // Arrange
    let (cassie, session) = sql_fixture();
    execute(&cassie, &session, "CREATE SEQUENCE replay_sql_sequence");
    execute(&cassie, &session, "BEGIN");
    execute(
        &cassie,
        &session,
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
    );
    execute(&cassie, &session, "SAVEPOINT before_sequence");
    execute(&cassie, &session, "SELECT nextval('replay_sql_sequence')");
    execute(&cassie, &session, "ROLLBACK TO SAVEPOINT before_sequence");
    execute(
        &cassie,
        &session,
        "INSERT INTO replay_sql_data (value) VALUES (7)",
    );

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));

    // Assert
    result.unwrap();
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts > 0);
    assert_eq!(writes.best_effort_attempts, 0);
}

#[test]
fn should_keep_the_buffered_policy_for_a_data_modifying_cte_row_write() {
    // Arrange
    let (cassie, session) = sql_fixture();
    for sql in [
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        "WITH inserted AS (INSERT INTO replay_sql_data (value) VALUES (7) RETURNING value) \
         INSERT INTO replay_sql_checkpoint (position) SELECT value FROM inserted",
    ] {
        execute(&cassie, &session, sql);
    }

    // Act
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));

    // Assert
    result.unwrap();
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts >= 1);
}

/// Commits a declared SQL projector transaction against simulated cloud
/// storage and returns the first native policy it used.
fn first_cloud_policy(configured_strict: bool, mixed: bool) -> Option<&'static str> {
    let path =
        std::env::temp_dir().join(format!("cassie-sql-cloud-policy-{}", uuid::Uuid::new_v4()));
    let config = CassieRuntimeConfig::default();
    let midge = cassie_storage::adapter::Midge::new_cloud_simulated_for_test(
        &path,
        &config.database,
        configured_strict,
    )
    .unwrap();
    let cassie = Cassie::new_with_midge_and_config(std::sync::Arc::new(midge), config).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("projector", None);
    for sql in [
        "CREATE TABLE replay_sql_data (value INT)",
        "CREATE SEQUENCE replay_sql_sequence",
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        "INSERT INTO replay_sql_data (value) VALUES (7)",
    ] {
        execute(&cassie, &session, sql);
    }
    if mixed {
        execute(&cassie, &session, "SELECT nextval('replay_sql_sequence')");
    }
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
    result.unwrap();
    writes.first_policy
}

#[test]
fn should_use_lazy_cloud_upload_for_declared_sql_projection_on_background_cloud() {
    // Arrange
    let mixed = false;

    // Act
    let policy = first_cloud_policy(false, mixed);

    // Assert
    assert_eq!(policy, Some("cloud_async"));
}

#[test]
fn should_reject_strict_cloud_configuration_before_open() {
    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-strict-cloud-{}", uuid::Uuid::new_v4()));

    // Act
    let result =
        cassie_storage::adapter::Midge::new_cloud_simulated_for_test(&path, "postgres", true);

    // Assert
    assert!(result.is_err());
}

#[test]
fn should_keep_mixed_sql_projection_on_cloud_async() {
    // Arrange
    let mixed = true;

    // Act
    let policy = first_cloud_policy(false, mixed);

    // Assert
    assert_eq!(policy, Some("cloud_async"));
}

/// Runs a declared transaction whose deferred `ON CONFLICT DO UPDATE` loses to
/// a concurrent committed row. `resolve_with_sequence` makes the conflict
/// resolution advance a sequence.
fn commit_after_losing_upsert_race(
    resolve_with_sequence: bool,
) -> cassie_storage::adapter::NativeCommitObservation {
    let (cassie, session) = sql_fixture();
    let other = cassie.create_session("other", None);
    let assignment = if resolve_with_sequence {
        "nextval('replay_sql_upsert_sequence')"
    } else {
        "excluded.value"
    };
    for sql in [
        "CREATE TABLE replay_sql_upsert (email TEXT UNIQUE, value BIGINT)",
        "CREATE SEQUENCE replay_sql_upsert_sequence",
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        &format!(
            "INSERT INTO replay_sql_upsert (email, value) VALUES ('a', 1) \
             ON CONFLICT (email) DO UPDATE SET value = {assignment}"
        ),
    ] {
        execute(&cassie, &session, sql);
    }
    assert_eq!(session.transaction_conflict_intents().len(), 1);
    cassie
        .midge
        .inject_committed_document_for_test(
            "replay_sql_upsert",
            "committed-competitor",
            &serde_json::json!({"email": "a", "value": 9}),
        )
        .unwrap();
    let competitor = other.clone();
    assert_eq!(
        cassie
            .get_document_for_session(
                Some(&competitor),
                "replay_sql_upsert",
                "committed-competitor"
            )
            .unwrap()
            .expect("committed competitor")
            .payload["value"],
        serde_json::json!(9)
    );
    let (result, writes) =
        observe_native_commits(|| cassie.execute_sql(&session, "COMMIT", vec![]));
    result.unwrap();
    writes
}

#[test]
fn should_keep_the_buffered_policy_for_a_lost_upsert_race_without_a_strict_effect() {
    // Arrange
    let resolve_with_sequence = false;

    // Act
    let writes = commit_after_losing_upsert_race(resolve_with_sequence);

    // Assert
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts >= 1);
}

#[test]
fn should_keep_buffered_for_a_lost_upsert_race_resolved_with_a_sequence_effect() {
    // Arrange
    let resolve_with_sequence = true;

    // Act
    let writes = commit_after_losing_upsert_race(resolve_with_sequence);

    // Assert
    assert_eq!(writes.first_policy, Some("local_buffered"));
    assert!(writes.primary_buffered_attempts > 0);
}

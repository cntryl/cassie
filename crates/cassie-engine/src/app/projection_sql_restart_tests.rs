//! A declared replayable SQL transaction keeps its rows and checkpoint atomic across restart.

use std::io::Write;

use cassie_storage::adapter::Midge;

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;

const STALE_LOCK: &str = ".midge_leader.lock";
const LEASE: std::time::Duration = std::time::Duration::from_secs(2);

fn open(path: &std::path::Path) -> Cassie {
    let config = CassieRuntimeConfig::default();
    let midge = cassie_storage::adapter::Midge::new_local_short_lease_for_test(
        path,
        &config.database,
        LEASE,
    )
    .unwrap();
    let cassie = Cassie::new_with_midge_and_config(std::sync::Arc::new(midge), config).unwrap();
    cassie.startup().unwrap();
    cassie
}

/// Reopens after a killed process. The dead writer's lease stays held until it
/// expires, so opening is retried for a bounded time; this waits on an external
/// expiry, not on a scheduling race.
fn open_after_kill(path: &std::path::Path) -> Cassie {
    start_midge(reopen_midge_after_kill(path))
}

fn start_midge(midge: Midge) -> Cassie {
    let cassie = configure_midge(midge);
    cassie.startup().unwrap();
    cassie
}

fn configure_midge(midge: Midge) -> Cassie {
    Cassie::new_with_midge_and_config(std::sync::Arc::new(midge), CassieRuntimeConfig::default())
        .unwrap()
}

fn reopen_midge_after_kill(path: &std::path::Path) -> Midge {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let config = CassieRuntimeConfig::default();
        let midge = cassie_storage::adapter::Midge::new_local_short_lease_for_test(
            path,
            &config.database,
            LEASE,
        );
        match midge {
            Ok(midge) => return midge,
            Err(error) if std::time::Instant::now() < deadline => {
                let message = error.to_string();
                assert!(message.contains("Writer lease held"));
                if message.contains(STALE_LOCK) {
                    // The kill landed during a lease renewal. Midge will not
                    // remove the lock itself; an operator who has confirmed
                    // the writer is dead removes it by hand.
                    let _ = std::fs::remove_file(path.join(STALE_LOCK));
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            Err(error) => panic!("the dead writer's lease did not expire: {error}"),
        }
    }
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie.execute_sql(session, sql, vec![]).unwrap();
}

fn count(cassie: &Cassie, session: &CassieSession, table: &str) -> usize {
    cassie
        .execute_sql(session, &format!("SELECT * FROM {table}"), vec![])
        .unwrap()
        .rows()
        .len()
}

fn path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cassie-replayable-restart-{}",
        uuid::Uuid::new_v4()
    ))
}

fn declare_and_write(cassie: &Cassie, session: &CassieSession, rows: usize) {
    declare_mode_and_write(cassie, session, "replayable", rows);
}

fn declare_mode_and_write(cassie: &Cassie, session: &CassieSession, mode: &str, rows: usize) {
    run(cassie, session, "BEGIN");
    run(
        cassie,
        session,
        &format!("SET LOCAL cassie.projection_write_mode = '{mode}'"),
    );
    for value in 0..rows {
        run(
            cassie,
            session,
            &format!("INSERT INTO restart_data (value) VALUES ({value})"),
        );
    }
    run(
        cassie,
        session,
        "INSERT INTO restart_checkpoint (position) VALUES (1)",
    );
}

fn create_tables(cassie: &Cassie, session: &CassieSession) {
    run(cassie, session, "CREATE TABLE restart_data (value INT)");
    run(
        cassie,
        session,
        "CREATE TABLE restart_checkpoint (position INT)",
    );
}

#[test]
fn should_recover_the_committed_projection_after_a_clean_restart() {
    // Arrange
    let path = path();
    let cassie = open(&path);
    let session = cassie.create_session("projector", None);
    create_tables(&cassie, &session);
    declare_and_write(&cassie, &session, 3);
    run(&cassie, &session, "COMMIT");

    // Act
    cassie.shutdown();
    drop(cassie);
    let recovered = open(&path);
    let session = recovered.create_session("projector", None);

    // Assert
    assert_eq!(count(&recovered, &session, "restart_data"), 3);
    assert_eq!(count(&recovered, &session, "restart_checkpoint"), 1);
}

#[test]
fn should_recover_neither_rows_nor_checkpoint_for_an_uncommitted_declared_transaction() {
    // Arrange
    let path = path();
    let cassie = open(&path);
    let session = cassie.create_session("projector", None);
    create_tables(&cassie, &session);
    declare_and_write(&cassie, &session, 3);

    // Act
    cassie.shutdown();
    drop(cassie);
    let recovered = open(&path);
    let session = recovered.create_session("projector", None);

    // Assert
    assert_eq!(count(&recovered, &session, "restart_data"), 0);
    assert_eq!(count(&recovered, &session, "restart_checkpoint"), 0);
}

#[test]
fn should_recover_the_projection_atomically_without_a_shutdown() {
    // Arrange
    let path = path();
    let cassie = open(&path);
    let session = cassie.create_session("projector", None);
    create_tables(&cassie, &session);
    declare_and_write(&cassie, &session, 3);
    run(&cassie, &session, "COMMIT");

    // Act: the process ends without a shutdown. Buffered WAL may not have
    // reached disk, so the committed transaction may be absent, but never partial.
    drop(session);
    drop(cassie);
    let recovered = open(&path);
    let session = recovered.create_session("projector", None);
    let tables = [
        count(&recovered, &session, "restart_data"),
        count(&recovered, &session, "restart_checkpoint"),
    ];

    // Assert
    assert!(tables == [3, 1] || tables == [0, 0]);
}

const KILL_PATH: &str = "CASSIE_TEST_KILL_CHILD_PATH";
const KILL_MODE: &str = "CASSIE_TEST_KILL_CHILD_MODE";
const KILL_METADATA_FAILURE: &str = "CASSIE_TEST_KILL_METADATA_FAILURE";
const KILL_STALE_BOUNDARY: &str = "CASSIE_TEST_KILL_STALE_BOUNDARY";
const STALE_PRECOMMIT_MARKER: &str = "cassie-restart-child-before-stale-publication";
const STALE_POSTCOMMIT_MARKER: &str = "cassie-restart-child-after-stale-publication";
const COMMITTED_MARKER: &str = "cassie-restart-child-commit-acknowledged";
const KILL_CHILD: &str =
    "app::projection_sql_restart_tests::should_commit_then_abort_as_the_kill_child";

/// Runs this test binary as a child that commits and then aborts without any
/// shutdown, so the store is left exactly as a killed process leaves it.
fn commit_in_a_child_that_aborts(path: &std::path::Path, mode: &str) {
    commit_in_a_child_with_failure_that_aborts(path, mode, false, "");
}

fn commit_in_a_child_with_failure_that_aborts(
    path: &std::path::Path,
    mode: &str,
    metadata_failure: bool,
    stale_boundary: &str,
) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", KILL_CHILD, "--test-threads=1"])
        .env(KILL_PATH, path)
        .env(KILL_MODE, mode)
        .env(KILL_STALE_BOUNDARY, stale_boundary)
        .env(
            KILL_METADATA_FAILURE,
            if metadata_failure { "1" } else { "0" },
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(!output.status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(output.status.signal(), Some(6), "child did not abort");
    }
    let marker = match stale_boundary {
        "before" => STALE_PRECOMMIT_MARKER,
        "after" => STALE_POSTCOMMIT_MARKER,
        _ => COMMITTED_MARKER,
    };
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(marker),
        "child did not acknowledge its commit: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn recovered_tables(path: &std::path::Path) -> [usize; 2] {
    let recovered = open_after_kill(path);
    let session = recovered.create_session("projector", None);
    [
        count(&recovered, &session, "restart_data"),
        count(&recovered, &session, "restart_checkpoint"),
    ]
}

#[test]
fn should_commit_then_abort_as_the_kill_child() {
    // Arrange
    let (Some(path), Some(mode)) = (std::env::var_os(KILL_PATH), std::env::var_os(KILL_MODE))
    else {
        return;
    };
    let cassie = open(std::path::Path::new(&path));
    let session = cassie.create_session("projector", None);
    let stale_boundary = std::env::var(KILL_STALE_BOUNDARY).unwrap_or_default();

    // Act
    if stale_boundary.is_empty() {
        create_tables(&cassie, &session);
        sync_everything_written(&cassie);
        declare_mode_and_write(&cassie, &session, mode.to_str().unwrap(), 3);
    } else {
        stage_stale_event(&cassie, &session);
    }
    if !stale_boundary.is_empty() {
        let after_commit = stale_boundary == "after";
        let collection = cassie.midge.canonical_collection_name("restart_data");
        let midge = std::sync::Arc::clone(&cassie.midge);
        cassie.midge.set_stale_hash_publication_hook_for_test(
            collection.clone(),
            after_commit,
            Box::new(move || {
                let prefix = read_stale_event_prefix(&midge, &collection);
                assert_eq!((prefix.rows, prefix.checkpoints), (513, 1));
                assert_stale_event_prefix(&prefix, &stale_boundary);
                if after_commit {
                    // Make the exact completed prefix recoverable without
                    // depending on the buffered WAL scheduler.
                    midge.flush_data_family_for_collection(&collection).unwrap();
                    abort_at_marker(STALE_POSTCOMMIT_MARKER);
                }
                abort_at_marker(STALE_PRECOMMIT_MARKER);
            }),
        );
    }
    let metadata_failure = std::env::var(KILL_METADATA_FAILURE).as_deref() == Ok("1");
    if metadata_failure {
        cassie_storage::adapter::set_projection_metadata_persistence_failure_point(true);
    }
    run(&cassie, &session, "COMMIT");
    if metadata_failure {
        let checkpoint = cassie.midge.canonical_collection_name("restart_checkpoint");
        assert!(cassie
            .midge
            .has_projection_hash_maintenance_debt(&checkpoint)
            .unwrap());
        assert!(cassie.midge.root_hash(&checkpoint).unwrap().is_none());
        sync_everything_written(&cassie);
    }
    // Assert: unreachable. The process ends here without running any teardown.
    abort_at_marker(COMMITTED_MARKER);
}

/// A killed process loses the commits that no sync has covered yet.
fn sync_everything_written(cassie: &Cassie) {
    let collection = cassie.midge.canonical_collection_name("restart_data");
    cassie
        .midge
        .flush_data_family_for_collection(&collection)
        .unwrap();
}

fn abort_at_marker(marker: &str) -> ! {
    writeln!(std::io::stderr(), "{marker}").unwrap();
    std::io::stderr().flush().unwrap();
    std::process::abort();
}

fn stage_stale_event(cassie: &Cassie, session: &CassieSession) {
    for sql in [
        "BEGIN",
        "SET LOCAL cassie.projection_write_mode = 'replayable'",
        "INSERT INTO restart_data VALUES (513)",
        "INSERT INTO restart_z_checkpoint VALUES (1)",
    ] {
        run(cassie, session, sql);
    }
}

#[test]
fn should_repair_failed_replayable_hash_publication_after_process_loss() {
    // Arrange
    let path = path();
    commit_in_a_child_with_failure_that_aborts(&path, "replayable", true, "");

    // Act
    let recovered = open_after_kill(&path);
    let session = recovered.create_session("projector", None);
    let source = recovered
        .midge
        .canonical_collection_name("restart_checkpoint");
    let manifest = recovered
        .midge
        .projection_manifest_snapshot(&source, true)
        .unwrap();

    // Assert
    let data = recovered
        .execute_sql(
            &session,
            "SELECT value FROM restart_data ORDER BY value",
            vec![],
        )
        .unwrap();
    let checkpoint = recovered
        .execute_sql(&session, "SELECT position FROM restart_checkpoint", vec![])
        .unwrap();
    assert_eq!(
        data.rows(),
        &[
            vec![crate::types::Value::Int64(0)],
            vec![crate::types::Value::Int64(1)],
            vec![crate::types::Value::Int64(2)]
        ]
    );
    assert_eq!(checkpoint.rows(), &[vec![crate::types::Value::Int64(1)]]);
    let root = manifest.root.expect("repaired checkpoint root");
    assert_eq!(root.row_count, 1);
    assert_eq!(manifest.metadata.hashes.root.digest, Some(root.digest));
    assert!(!recovered
        .midge
        .has_projection_hash_maintenance_debt(&source)
        .unwrap());
}

#[test]
fn should_reject_strict_declaration_before_persisting_the_transaction() {
    // Arrange
    let path = path();

    // Act
    let cassie = open(&path);
    let session = cassie.create_session("projector", None);
    create_tables(&cassie, &session);
    run(&cassie, &session, "BEGIN");
    let rejected = cassie.execute_sql(
        &session,
        "SET LOCAL cassie.projection_write_mode = 'strict'",
        vec![],
    );
    assert!(rejected.is_err());
    run(&cassie, &session, "ROLLBACK");
    cassie.shutdown();
    drop(cassie);

    // Assert
    assert_eq!(recovered_tables(&path), [0, 0]);
}

#[test]
fn should_recover_a_replayable_commit_all_or_nothing_after_the_process_is_killed() {
    // Arrange
    let path = path();

    // Act
    commit_in_a_child_that_aborts(&path, "replayable");
    let tables = recovered_tables(&path);

    // Assert
    assert!(tables == [3, 1] || tables == [0, 0]);
}

#[test]
fn should_replay_from_the_recovered_checkpoint_after_a_replayable_process_loss() {
    // Arrange
    let path = path();
    commit_in_a_child_that_aborts(&path, "replayable");
    let recovered = open_after_kill(&path);
    let session = recovered.create_session("projector", None);
    let rows = |sql| {
        recovered
            .execute_sql(&session, sql, vec![])
            .unwrap()
            .rows()
            .to_vec()
    };
    let checkpoint_before = rows("SELECT position FROM restart_checkpoint");
    let data_before = rows("SELECT value FROM restart_data ORDER BY value");
    let expected_data = vec![
        vec![crate::types::Value::Int64(0)],
        vec![crate::types::Value::Int64(1)],
        vec![crate::types::Value::Int64(2)],
    ];
    let expected_checkpoint = vec![vec![crate::types::Value::Int64(1)]];

    // Act
    if checkpoint_before.is_empty() {
        declare_and_write(&recovered, &session, 3);
        run(&recovered, &session, "COMMIT");
    }
    let data_after = rows("SELECT value FROM restart_data ORDER BY value");
    let checkpoint_after = rows("SELECT position FROM restart_checkpoint");

    // Assert
    assert!(
        (checkpoint_before.is_empty() && data_before.is_empty())
            || (checkpoint_before == expected_checkpoint && data_before == expected_data)
    );
    assert_eq!(data_after, expected_data);
    assert_eq!(checkpoint_after, expected_checkpoint);
    for table in ["restart_data", "restart_checkpoint"] {
        let collection = recovered.midge.canonical_collection_name(table);
        let manifest = recovered
            .midge
            .projection_manifest_snapshot(&collection, true)
            .unwrap();
        let root = manifest.root.expect("recovered current hash root");
        assert_eq!(manifest.metadata.hashes.root.digest, Some(root.digest));
        assert!(!recovered
            .midge
            .has_projection_hash_maintenance_debt(&collection)
            .unwrap());
    }
}

/// Refs #1630.
#[test]
fn should_reconcile_owned_stale_hashes_across_terminal_process_loss() {
    use crate::catalog::ProjectionVerificationState::{Current, Stale};

    for boundary in ["before", "after"] {
        // Arrange
        let path = path();
        let cassie = open(&path);
        let session = cassie.create_session("projector", None);
        run(&cassie, &session, "CREATE TABLE restart_data (value INT)");
        // Maintenance visits tables in name order. The named growing
        // table hook fires before the checkpoint's eager hash publication.
        run(
            &cassie,
            &session,
            "CREATE TABLE restart_z_checkpoint (position INT)",
        );
        run(
            &cassie,
            &session,
            "INSERT INTO restart_data SELECT x FROM generate_series(1, 512) AS s(x)",
        );
        drop(session);
        cassie.shutdown();
        drop(cassie);

        // Act
        commit_in_a_child_with_failure_that_aborts(&path, "replayable", false, boundary);
        let recovered = configure_midge(reopen_midge_after_kill(&path));
        let collection = recovered.midge.canonical_collection_name("restart_data");
        let durable = read_stale_event_prefix(&recovered.midge, &collection);
        recovered.startup().unwrap();
        let session = recovered.create_session("projector", None);
        let recovered_checkpoint = count(&recovered, &session, "restart_z_checkpoint");
        if recovered_checkpoint == 0 {
            stage_stale_event(&recovered, &session);
            run(&recovered, &session, "COMMIT");
        }
        let manifest = recovered
            .midge
            .projection_manifest_snapshot(&collection, false)
            .unwrap();

        // Assert
        assert_eq!(recovered_checkpoint, durable.checkpoints);
        assert_stale_event_prefix(&durable, boundary);
        let event = recovered
            .execute_sql(
                &session,
                "SELECT value FROM restart_data WHERE value = 513",
                vec![],
            )
            .unwrap();
        assert_eq!(event.rows(), &[vec![crate::types::Value::Int64(513)]]);
        let checkpoint = recovered
            .execute_sql(
                &session,
                "SELECT position FROM restart_z_checkpoint",
                vec![],
            )
            .unwrap();
        assert_eq!(checkpoint.rows(), &[vec![crate::types::Value::Int64(1)]]);
        assert_eq!(manifest.metadata.hashes.root.row_count, 513);
        match manifest.metadata.hashes.root.state {
            Stale => assert!(manifest.root.is_none()),
            Current => assert_eq!(manifest.root.unwrap().row_count, 513),
            state => panic!("{boundary}: unexpected recovered hash state {state:?}"),
        }
        drop(session);
        recovered.shutdown();
        drop(recovered);
        std::fs::remove_dir_all(path).unwrap();
    }
}

struct StaleEventPrefix {
    rows: usize,
    checkpoints: usize,
    debt: bool,
    root: Option<u64>,
    state: crate::catalog::ProjectionVerificationState,
    published_rows: u64,
}

fn read_stale_event_prefix(midge: &Midge, collection: &str) -> StaleEventPrefix {
    let checkpoint = midge.canonical_collection_name("restart_z_checkpoint");
    let metadata = midge.projection_metadata(collection).unwrap().unwrap();
    let debt = midge
        .maintenance_debt_for(collection, "projection_hash")
        .unwrap();
    if let Some(debt) = &debt {
        assert_eq!(debt.collection, collection);
        assert_eq!(debt.artifact, "projection_hash");
        assert_eq!(
            debt.target_generation,
            midge.collection_generation(collection).unwrap()
        );
    }
    StaleEventPrefix {
        rows: midge.scan_documents(collection).unwrap().len(),
        checkpoints: midge.scan_documents(&checkpoint).unwrap().len(),
        debt: debt.is_some(),
        root: midge
            .stored_hash_root_for_test(collection)
            .unwrap()
            .map(|root| root.row_count),
        state: metadata.hashes.root.state,
        published_rows: metadata.hashes.root.row_count,
    }
}

fn assert_stale_event_prefix(prefix: &StaleEventPrefix, boundary: &str) {
    use crate::catalog::ProjectionVerificationState::{Current, Stale};

    match (prefix.rows, prefix.checkpoints, prefix.debt) {
        (512, 0, false) if boundary == "before" => {
            assert_eq!(prefix.root, Some(512));
            assert_eq!(prefix.state, Current);
            assert_eq!(prefix.published_rows, 512);
        }
        (513, 1, true) if boundary == "before" => {
            assert_eq!(prefix.root, None);
            assert_eq!(prefix.state, Current);
            assert_eq!(prefix.published_rows, 512);
        }
        (513, 1, false) => {
            assert_eq!(boundary, "after");
            assert_eq!(prefix.root, None);
            assert_eq!(prefix.state, Stale);
            assert_eq!(prefix.published_rows, 513);
        }
        state => panic!("{boundary}: invalid recovered row/checkpoint/debt state {state:?}"),
    }
}

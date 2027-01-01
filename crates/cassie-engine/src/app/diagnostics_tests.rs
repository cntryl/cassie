//! Readiness reports every storage state that refuses work.
use super::{readiness, StorageHealth};
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;

#[test]
fn should_report_a_fenced_writer_as_not_ready() {
    // Arrange
    let storage = StorageHealth::WriterFenced;

    // Act
    let reported = readiness(true, storage);

    // Assert
    assert_eq!(reported, ("storage_fenced", false));
}

#[test]
fn should_report_a_started_healthy_server_as_ready() {
    // Arrange
    let storage = StorageHealth::Writable;

    // Act
    let reported = readiness(true, storage);

    // Assert
    assert_eq!(reported, ("ok", true));
}

#[test]
fn should_report_a_started_memory_server_as_ready() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");

    // Act
    let health = cassie.health();

    // Assert
    assert_eq!(health["status"], "ok", "{health}");
    assert_eq!(health["ready"], true);
}

/// Refs #2760.
#[test]
fn should_read_no_stored_rows_for_metrics() {
    // Arrange
    let directory = std::env::temp_dir().join(format!("cassie-metrics-{}", uuid::Uuid::new_v4()));
    let cassie = Cassie::new_with_data_dir(&directory).expect("local fixture");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE stored (id INT, body TEXT)",
        "INSERT INTO stored SELECT n, repeat('x', 200) FROM generate_series(1, 2000) AS s(n)",
    ] {
        cassie
            .execute_sql(&session, statement, vec![])
            .expect(statement);
    }
    cassie
        .midge
        .flush_data_family_for_collection("stored")
        .expect("move the rows to files");
    let blocks_read = || {
        cassie
            .midge
            .native_runtime_metrics_within(std::time::Duration::from_secs(5))
            .expect("storage metrics")
            .sst_data_blocks_read_total
    };
    let before = blocks_read();

    // Act
    let metrics = cassie.metrics();
    let after_metrics = blocks_read();
    let report = cassie.midge.capacity_report(None).expect("capacity");
    let after_report = blocks_read();

    // Assert
    assert_eq!(after_metrics, before);
    assert!(after_report > after_metrics, "the full report reads blocks");
    assert!(report.categories["row_blobs"].entries >= 2000);
    assert_eq!(metrics["capacity"]["supported"], true);
    assert!(metrics["capacity"]["families"]["data"]["file_bytes"].as_u64() > Some(0));

    cassie.shutdown();
    drop((session, cassie));
    std::fs::remove_dir_all(directory).expect("remove fixture");
}

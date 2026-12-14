//! Owned shutdown and cloud namespace bootstrap.
use std::sync::Arc;
use std::time::Duration;

use cntryl_midge::{OpenOptions, WriteOptions};

use super::Midge;
use crate::adapter::storage_config::WritePolicy;

#[test]
fn should_propagate_native_busy_when_an_owned_baseline_has_an_active_transaction() {
    // Arrange
    let midge = Arc::new(Midge::new_in_memory("postgres").unwrap());
    let family = midge
        .engine
        .create_column_family("owned_shutdown_probe")
        .unwrap();
    let transaction = midge
        .engine
        .begin_tx(family.id(), cntryl_midge::TransactionMode::ReadWrite)
        .unwrap();
    assert_eq!(Arc::strong_count(&midge), 1);

    // Act
    let result = midge.shutdown_owned_for_test(Duration::from_secs(30));

    // Assert
    assert!(
        matches!(result, Err(cntryl_midge::MidgeError::Busy(message))
        if !message.starts_with("owned fixture shutdown requires exclusive adapter ownership"))
    );
    drop(transaction);
}

#[test]
fn should_bootstrap_a_fresh_cloud_backed_namespace() {
    // Arrange
    let cache =
        std::env::temp_dir().join(format!("cassie-cloud-bootstrap-{}", uuid::Uuid::new_v4()));
    let options = OpenOptions::cloud_simulated(&cache, "cassie-test", "bootstrap")
        .build()
        .expect("simulated cloud options");
    let midge =
        Midge::open_with_write_policy(options, "postgres", WritePolicy::CloudBackground, false)
            .expect("open simulated cloud");

    // Act
    let layout = midge
        .bootstrap_families()
        .expect("bootstrap cloud families");

    // Assert
    let schema_tx = midge
        .engine
        .begin_tx(layout.schema.id(), cntryl_midge::TransactionMode::ReadOnly)
        .expect("schema transaction");
    assert_eq!(
        schema_tx
            .get(&crate::adapter::key_encoding::layout_marker_key())
            .expect("read layout marker"),
        Some(
            crate::adapter::key_encoding::LAYOUT_MARKER_VALUE
                .to_vec()
                .into()
        )
    );
    assert_eq!(midge.write_options_buffered(), WriteOptions::cloud_async());
    drop(midge);
    for attempt in 0..10 {
        match std::fs::remove_dir_all(&cache) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty && attempt < 9 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("remove cloud cache: {error}"),
        }
    }
}

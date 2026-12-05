use std::num::NonZeroUsize;

use super::{open_config_from_with_lease_loss, OpenOptions, Path};

const MIB: usize = 1024 * 1024;

fn configured_options(mode: &str, cap: Option<NonZeroUsize>) -> OpenOptions {
    let env = |key: &str| match key {
        "CASSIE_STORAGE_MODE" => Some(mode.to_owned()),
        "CASSIE_STORAGE_PROVIDER" => Some("sqrzl-s3".to_owned()),
        _ => None,
    };
    open_config_from_with_lease_loss(
        Path::new("./unused"),
        &env,
        Some(192 * MIB),
        Some(32 * MIB),
        cap,
        None,
    )
    .expect("environment-selected storage options")
    .open_options
}

#[test]
fn should_cap_the_cloud_runtime_flush_threshold_without_changing_replay_inputs() {
    // Arrange
    let original = configured_options("cloud", None);
    let cap = NonZeroUsize::new(original.memtable_flush_threshold() / 2)
        .expect("positive lower threshold");

    // Act
    let capped = configured_options("cloud", Some(cap));

    // Assert
    assert_eq!(capped.memtable_flush_threshold(), cap.get());
    assert_eq!(capped.memory_budget(), original.memory_budget());
    assert_eq!(capped.memory_budget_bytes(), original.memory_budget_bytes());
    assert_eq!(capped.memtable_size_limit(), original.memtable_size_limit());
    assert_eq!(
        capped.local_storage_budget_bytes(),
        original.local_storage_budget_bytes()
    );
    assert_eq!(
        capped.transaction_memory_pool_size(),
        original.transaction_memory_pool_size()
    );
    assert_eq!(capped.wal_buffer_size(), original.wal_buffer_size());
    assert_eq!(
        capped.cloud_write_policy_value(),
        original.cloud_write_policy_value()
    );
}

#[test]
fn should_keep_the_smaller_native_cloud_flush_threshold() {
    // Arrange
    let original = configured_options("cloud", None);

    // Act
    let capped = configured_options("cloud", Some(NonZeroUsize::MAX));

    // Assert
    assert_eq!(
        capped.memtable_flush_threshold(),
        original.memtable_flush_threshold()
    );
}

#[test]
fn should_keep_local_storage_options_when_a_cloud_flush_cap_is_supplied() {
    // Arrange
    let original = configured_options("local", None);

    // Act
    let local = configured_options("local", NonZeroUsize::new(1));

    // Assert
    assert_eq!(local.memory_budget_bytes(), 192 * MIB);
    assert_eq!(local.memtable_size_limit(), 32 * MIB);
    assert_eq!(
        local.memtable_flush_threshold(),
        original.memtable_flush_threshold()
    );
}

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use cassie_storage::adapter::NativeMemoryConfiguration;
use cntryl_midge::{MemoryBudget, OpenOptions};

#[test]
fn should_let_memory_storage_fill_its_budget_with_rows() {
    // Arrange
    const BUDGET: usize = 1024 * 1024 * 1024;
    let config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(BUDGET),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let configured = Cassie::new_in_memory_with_config(config).expect("sized instance");
    let automatic =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("instance");

    // Assert
    let configured = configured.midge.native_memory_configuration();
    assert_eq!(configured.mode, "memory");
    assert_eq!(configured.total, BUDGET);
    assert_eq!(configured.memtable_limit, BUDGET / 3);
    let automatic = automatic.midge.native_memory_configuration();
    assert_eq!(automatic.memtable_limit, automatic.total / 3);
}

#[test]
fn should_forward_explicit_memory_limits_to_the_native_builder() {
    // Arrange
    let config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(64 * 1024 * 1024),
        storage_memtable_size_bytes: Some(16 * 1024 * 1024),
        ..CassieRuntimeConfig::default()
    };
    let options = OpenOptions::in_memory()
        .memory_budget(MemoryBudget::Bytes(64 * 1024 * 1024))
        .with_memtable_size_limit(16 * 1024 * 1024)
        .build()
        .expect("native options");
    let expected = NativeMemoryConfiguration {
        mode: "memory",
        total: options.memory_budget_bytes(),
        memtable_limit: options.memtable_size_limit(),
        flush_threshold: options.memtable_flush_threshold(),
        transaction_pool: options.transaction_memory_pool_size(),
        cloud_wal_recovery_budget_bytes: None,
    };

    // Act
    let cassie = Cassie::new_in_memory_with_config(config).expect("configured memory instance");
    let actual = cassie
        .midge
        .native_memory_diagnostics()
        .expect("native runtime readback");

    // Assert
    assert_eq!(actual.configuration, expected);
    assert_eq!(actual.configuration.mode, "memory");
    assert_eq!(actual.configuration.total, 64 * 1024 * 1024);
    assert_eq!(actual.configuration.memtable_limit, 16 * 1024 * 1024);
    assert!(!actual.runtime.write_stalled);
    assert!(actual.cloud_wal_recovery_memory.is_none());
}

#[test]
fn should_retain_native_rejection_of_an_incompatible_memory_profile() {
    // Arrange
    let config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(1024 * 1024 * 1024),
        storage_memtable_size_bytes: Some(512 * 1024 * 1024),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let error = Cassie::new_in_memory_with_config(config)
        .err()
        .expect("two generations and pools exceed one GiB");

    // Assert
    assert!(error.to_string().contains("memtables"), "{error}");
}

#[test]
fn should_apply_explicit_native_memory_limits_to_local_storage() {
    // Arrange
    let path = std::env::temp_dir().join(format!(
        "cassie-native-memory-scope-{}",
        uuid::Uuid::new_v4()
    ));
    let config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(192 * 1024 * 1024),
        storage_memtable_size_bytes: Some(32 * 1024 * 1024),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let cassie = Cassie::new_local_with_data_dir_and_config(&path, config)
        .expect("configured local instance");
    let actual = cassie.midge.native_memory_configuration().clone();
    drop(cassie);
    std::fs::remove_dir_all(path).expect("local fixture cleanup");

    // Assert
    assert_eq!(actual.mode, "local");
    assert_eq!(actual.total, 192 * 1024 * 1024);
    assert_eq!(actual.memtable_limit, 32 * 1024 * 1024);
}

#[test]
fn should_reject_a_configured_cloud_replay_allowance_in_explicit_memory_mode() {
    // Arrange
    let config = CassieRuntimeConfig {
        storage_cloud_wal_recovery_memory_budget_bytes: Some(32 * 1024 * 1024),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let refused = Cassie::new_in_memory_with_config(config)
        .err()
        .expect("cloud recovery is unavailable for explicit memory storage");

    // Assert
    assert!(refused.to_string().contains("cloud WAL recovery"));
}

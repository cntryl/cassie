use super::{apply_container_limits, CassieRuntimeConfig};

const MIB: usize = 1024 * 1024;
const CGROUP: usize = 512 * MIB;
const STORAGE_CAP: usize = 192 * MIB;
const AUTOMATIC_BUDGET: usize = 256 * MIB;

#[test]
fn should_cap_automatic_cloud_runtime_and_keep_the_original_replay_budget() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();

    // Act
    apply_container_limits(&mut config, Some(CGROUP), 1, || Ok(AUTOMATIC_BUDGET), true)
        .expect("finite cloud profile");

    // Assert
    assert_eq!(config.storage_memory_budget_bytes, Some(STORAGE_CAP));
    assert_eq!(
        config.storage_cloud_wal_recovery_memory_budget_bytes,
        Some(AUTOMATIC_BUDGET)
    );
    assert_eq!(config.limits.max_query_workers, 1);
    assert!(config.limits.pgwire_max_connections < 256);
}

#[test]
fn should_keep_explicit_cloud_replay_when_capping_automatic_runtime() {
    // Arrange
    let mut config = CassieRuntimeConfig {
        storage_cloud_wal_recovery_memory_budget_bytes: Some(64 * MIB),
        ..CassieRuntimeConfig::default()
    };

    // Act
    apply_container_limits(&mut config, Some(CGROUP), 1, || Ok(AUTOMATIC_BUDGET), true)
        .expect("finite cloud profile with an explicit replay budget");

    // Assert
    assert_eq!(config.storage_memory_budget_bytes, Some(STORAGE_CAP));
    assert_eq!(
        config.storage_cloud_wal_recovery_memory_budget_bytes,
        Some(64 * MIB)
    );
}

#[test]
fn should_keep_permitted_explicit_cloud_runtime_above_the_automatic_cap() {
    // Arrange
    let mut config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(AUTOMATIC_BUDGET),
        storage_cloud_wal_recovery_memory_budget_bytes: Some(64 * MIB),
        ..CassieRuntimeConfig::default()
    };

    // Act
    apply_container_limits(
        &mut config,
        Some(CGROUP),
        1,
        || panic!("explicit cloud memory does not need automatic sizing"),
        true,
    )
    .expect("finite cloud profile with explicit native budgets");

    // Assert
    assert_eq!(config.storage_memory_budget_bytes, Some(AUTOMATIC_BUDGET));
    assert_eq!(
        config.storage_cloud_wal_recovery_memory_budget_bytes,
        Some(64 * MIB)
    );
}

#[test]
fn should_ignore_a_cloud_runtime_only_override_when_deriving_the_cap() {
    // Arrange
    let mut config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(64 * MIB),
        storage_memtable_size_bytes: Some(16 * MIB),
        ..CassieRuntimeConfig::default()
    };

    // Act
    apply_container_limits(&mut config, Some(CGROUP), 1, || Ok(AUTOMATIC_BUDGET), true)
        .expect("finite cloud profile with legacy native overrides");

    // Assert
    assert_eq!(config.storage_memory_budget_bytes, Some(STORAGE_CAP));
    assert_eq!(config.storage_memtable_size_bytes, Some(16 * MIB));
    assert_eq!(
        config.storage_cloud_wal_recovery_memory_budget_bytes,
        Some(AUTOMATIC_BUDGET)
    );
}

#[test]
fn should_keep_native_cloud_defaults_when_the_cap_does_not_lower_runtime() {
    // Arrange
    let automatic_budgets = [STORAGE_CAP, STORAGE_CAP - 1];

    // Act
    let configurations = automatic_budgets.map(|budget| {
        let mut config = CassieRuntimeConfig::default();
        apply_container_limits(&mut config, Some(CGROUP), 1, || Ok(budget), true)
            .expect("finite cloud cap at or above the automatic budget");
        config
    });

    // Assert
    for config in configurations {
        assert_eq!(config.storage_memory_budget_bytes, None);
        assert_eq!(config.storage_cloud_wal_recovery_memory_budget_bytes, None);
    }
}

#[test]
fn should_keep_cloud_memory_settings_without_a_finite_cgroup() {
    // Arrange
    let budgets = [
        (None, None),
        (Some(AUTOMATIC_BUDGET), None),
        (None, Some(64 * MIB)),
        (Some(AUTOMATIC_BUDGET), Some(64 * MIB)),
    ];

    // Act
    let configurations = budgets.map(|(runtime, replay)| {
        let mut config = CassieRuntimeConfig {
            storage_memory_budget_bytes: runtime,
            storage_cloud_wal_recovery_memory_budget_bytes: replay,
            ..CassieRuntimeConfig::default()
        };
        apply_container_limits(
            &mut config,
            None,
            1,
            || panic!("unlimited cloud memory does not need automatic sizing"),
            true,
        )
        .expect("unlimited cloud profile");
        config
    });

    // Assert
    for (config, (runtime, replay)) in configurations.into_iter().zip(budgets) {
        assert_eq!(config.storage_memory_budget_bytes, runtime);
        assert_eq!(
            config.storage_cloud_wal_recovery_memory_budget_bytes,
            replay
        );
    }
}

#[test]
fn should_keep_the_local_and_memory_storage_cap_for_explicit_native_budgets() {
    // Arrange
    let mut config = CassieRuntimeConfig {
        storage_memory_budget_bytes: Some(AUTOMATIC_BUDGET),
        storage_memtable_size_bytes: Some(16 * MIB),
        ..CassieRuntimeConfig::default()
    };

    // Act
    apply_container_limits(
        &mut config,
        Some(CGROUP),
        1,
        || panic!("explicit local or memory storage does not need automatic sizing"),
        false,
    )
    .expect("finite noncloud profile with an explicit native budget");

    // Assert
    assert_eq!(config.storage_memory_budget_bytes, Some(STORAGE_CAP));
    assert_eq!(config.storage_memtable_size_bytes, Some(16 * MIB));
    assert_eq!(config.storage_cloud_wal_recovery_memory_budget_bytes, None);
}

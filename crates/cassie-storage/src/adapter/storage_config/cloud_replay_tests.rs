use std::num::NonZeroUsize;

use cntryl_midge::{MemoryBudget, MidgeError};

use super::{open_config_from_with_lease_loss, CassieError, OpenOptions, Path};

const MIB: usize = 1024 * 1024;

fn options(
    mode: &str,
    recovery: Option<usize>,
    runtime: Option<usize>,
    cap: Option<NonZeroUsize>,
) -> Result<OpenOptions, CassieError> {
    let env = |key: &str| match key {
        "CASSIE_STORAGE_MODE" => Some(mode.to_owned()),
        "CASSIE_STORAGE_PROVIDER" => Some("sqrzl-s3".to_owned()),
        "CASSIE_STORAGE_CLOUD_WAL_RECOVERY_MEMORY_BUDGET_BYTES" => {
            recovery.map(|bytes| bytes.to_string())
        }
        _ => None,
    };
    open_config_from_with_lease_loss(
        Path::new("./unused"),
        &env,
        runtime,
        Some(128 * MIB),
        cap,
        None,
    )
    .map(|config| config.open_options)
}

#[test]
fn should_keep_the_automatic_runtime_pool_with_only_a_replay_allowance() {
    // Arrange
    let baseline = options("cloud", None, None, None).expect("default native cloud options");

    // Act
    let startup_only =
        options("cloud", Some(64 * MIB), None, None).expect("explicit startup allowance");

    // Assert
    assert_eq!(
        startup_only.cloud_wal_recovery_memory_budget_bytes(),
        Some(64 * MIB)
    );
    assert_eq!(startup_only.memory_budget(), MemoryBudget::Auto);
    assert_eq!(
        startup_only.memory_budget_bytes(),
        baseline.memory_budget_bytes()
    );
    assert_eq!(
        startup_only.memtable_size_limit(),
        baseline.memtable_size_limit()
    );
}

#[test]
fn should_keep_legacy_cloud_memory_geometry_without_replay_opt_in() {
    // Arrange
    let baseline = options("cloud", None, None, None).expect("default native cloud options");

    // Act
    let legacy = options("cloud", None, Some(192 * MIB), None).expect("legacy cloud configuration");

    // Assert
    assert_eq!(legacy.memory_budget(), MemoryBudget::Auto);
    assert_eq!(legacy.memory_budget_bytes(), baseline.memory_budget_bytes());
    assert_eq!(
        legacy.cloud_wal_recovery_memory_budget_bytes(),
        Some(baseline.memory_budget_bytes())
    );
    assert_eq!(legacy.memtable_size_limit(), baseline.memtable_size_limit());
    assert_eq!(
        legacy.memtable_flush_threshold(),
        baseline.memtable_flush_threshold()
    );
}

#[test]
fn should_resolve_cloud_runtime_memory_independently_of_replay_memory() {
    // Arrange
    let baseline = options("cloud", Some(64 * MIB), Some(192 * MIB), None)
        .expect("explicit startup and runtime allowances");

    // Act
    let larger_runtime = options("cloud", Some(64 * MIB), Some(256 * MIB), None)
        .expect("only the runtime allowance changed");
    let larger_replay = options("cloud", Some(96 * MIB), Some(192 * MIB), None)
        .expect("only the startup allowance changed");

    // Assert
    assert_eq!(baseline.memory_budget_bytes(), 192 * MIB);
    assert_eq!(
        baseline.cloud_wal_recovery_memory_budget_bytes(),
        Some(64 * MIB)
    );
    assert_eq!(larger_runtime.memory_budget_bytes(), 256 * MIB);
    assert_eq!(
        larger_runtime.cloud_wal_recovery_memory_budget_bytes(),
        Some(64 * MIB)
    );
    assert_eq!(larger_replay.memory_budget_bytes(), 192 * MIB);
    assert_eq!(
        larger_replay.cloud_wal_recovery_memory_budget_bytes(),
        Some(96 * MIB)
    );
    assert_eq!(
        larger_replay.memtable_size_limit(),
        baseline.memtable_size_limit()
    );
    assert_eq!(
        larger_replay.transaction_memory_pool_size(),
        baseline.transaction_memory_pool_size()
    );
}

#[test]
fn should_preserve_independent_cloud_allowances_under_the_flush_cap() {
    // Arrange
    let cap = NonZeroUsize::new(4 * MIB).expect("positive flush cap");

    // Act
    let capped = options("cloud", Some(64 * MIB), Some(192 * MIB), Some(cap))
        .expect("capped cloud runtime flush threshold");

    // Assert
    assert_eq!(capped.memtable_flush_threshold(), cap.get());
    assert_eq!(capped.memory_budget_bytes(), 192 * MIB);
    assert_eq!(
        capped.cloud_wal_recovery_memory_budget_bytes(),
        Some(64 * MIB)
    );
}

#[test]
fn should_reject_an_explicit_replay_allowance_for_noncloud_storage() {
    // Arrange
    let modes = ["local", "memory"];

    // Act
    let refused = modes.map(|mode| options(mode, Some(64 * MIB), None, None));

    // Assert
    for outcome in refused {
        assert!(matches!(
            outcome,
            Err(CassieError::Native(MidgeError::InvalidArgument(_)))
        ));
    }
}

#[test]
fn should_preserve_the_native_recovery_allowance_refusal() {
    // Arrange
    let below_native_minimum = MIB;

    // Act
    let refused = options("cloud", Some(below_native_minimum), None, None);

    // Assert
    assert!(matches!(
        refused,
        Err(CassieError::Native(MidgeError::ResourceLimit(_)))
    ));
}

#[test]
fn should_read_the_opted_in_runtime_budget_for_a_direct_storage_open() {
    // Arrange
    let env = |key: &str| match key {
        "CASSIE_STORAGE_MODE" => Some("cloud".to_owned()),
        "CASSIE_STORAGE_PROVIDER" => Some("sqrzl-s3".to_owned()),
        "CASSIE_STORAGE_CLOUD_WAL_RECOVERY_MEMORY_BUDGET_BYTES" => Some((64 * MIB).to_string()),
        "CASSIE_STORAGE_MEMORY_BUDGET_BYTES" => Some((192 * MIB).to_string()),
        _ => None,
    };

    // Act
    let opened = super::open_config_from(Path::new("./unused"), &env)
        .expect("environment-only cloud settings")
        .open_options;

    // Assert
    assert_eq!(opened.memory_budget_bytes(), 192 * MIB);
    assert_eq!(
        opened.cloud_wal_recovery_memory_budget_bytes(),
        Some(64 * MIB)
    );
}

fn cloud_environment_with_ambient_memory(key: &str) -> Option<String> {
    match key {
        "CASSIE_STORAGE_MODE" => Some("cloud".to_owned()),
        "CASSIE_STORAGE_PROVIDER" => Some("sqrzl-s3".to_owned()),
        "CASSIE_STORAGE_CLOUD_WAL_RECOVERY_MEMORY_BUDGET_BYTES" => Some((96 * MIB).to_string()),
        "CASSIE_STORAGE_MEMORY_BUDGET_BYTES" => Some((192 * MIB).to_string()),
        _ => None,
    }
}

#[test]
fn should_keep_finalized_automatic_runtime_memory_with_an_ambient_value() {
    // Arrange
    let env = cloud_environment_with_ambient_memory;

    // Act
    let opened = super::open_config_from_with_cloud_wal_recovery(
        Path::new("./unused"),
        &env,
        None,
        None,
        Some(64 * MIB),
        None,
        None,
    )
    .expect("finalized startup-only configuration")
    .open_options;

    // Assert
    assert_eq!(opened.memory_budget(), MemoryBudget::Auto);
    assert_eq!(
        opened.cloud_wal_recovery_memory_budget_bytes(),
        Some(64 * MIB)
    );
}

#[test]
fn should_keep_finalized_default_replay_memory_with_an_ambient_value() {
    // Arrange
    let env = cloud_environment_with_ambient_memory;

    // Act
    let opened = super::open_config_from_with_cloud_wal_recovery(
        Path::new("./unused"),
        &env,
        Some(256 * MIB),
        None,
        None,
        None,
        None,
    )
    .expect("finalized configuration without replay opt-in")
    .open_options;

    // Assert
    assert_eq!(opened.memory_budget(), MemoryBudget::Auto);
    assert_eq!(
        opened.cloud_wal_recovery_memory_budget_bytes(),
        Some(opened.memory_budget_bytes())
    );
}

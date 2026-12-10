use crate::app::Cassie;
use crate::config::{CassieRuntimeConfig, CassieRuntimeConfigError};
use crate::runtime::RuntimeState;

const MEMORY: &str = "CASSIE_PGWIRE_SORT_SPILL_MEMORY_BYTES";
const DISK: &str = "CASSIE_PGWIRE_SORT_SPILL_DISK_BYTES";
const OWNERS: &str = "CASSIE_PGWIRE_SORT_SPILL_MAX_OWNERS";

fn configuration(
    memory: Option<&str>,
    disk: Option<&str>,
    owners: Option<&str>,
) -> Result<CassieRuntimeConfig, CassieRuntimeConfigError> {
    CassieRuntimeConfig::from_env_reader(|key| match key {
        MEMORY => memory.map(str::to_owned),
        DISK => disk.map(str::to_owned),
        OWNERS => owners.map(str::to_owned),
        _ => None,
    })
}

#[test]
fn should_keep_pgwire_sort_spill_disabled_without_explicit_limits() {
    // Arrange
    let config = configuration(None, None, None).expect("default config");

    // Act
    let runtime = RuntimeState::new(config.limits).expect("default runtime");
    let permit = runtime
        .try_acquire_pgwire_sort_spill()
        .expect("disabled policy");

    // Assert
    assert!(permit.is_none());
}

#[test]
fn should_refuse_incomplete_or_invalid_pgwire_sort_spill_limits() {
    // Arrange
    let too_many = (tokio::sync::Semaphore::MAX_PERMITS + 1).to_string();
    let invalid = [
        (Some("16384"), Some("65536"), None),
        (Some("0"), Some("65536"), Some("1")),
        (Some("16384"), Some(""), Some("1")),
        (Some("16384"), Some("65536"), Some("-1")),
        (Some("invalid"), Some("65536"), Some("1")),
        (Some("16384"), Some("18446744073709551616"), Some("1")),
        (Some("16384"), Some("65536"), Some(&too_many)),
        (Some("16384"), Some("18446744073709551615"), Some("2")),
    ];

    // Act
    let failures = invalid.map(|(memory, disk, owners)| configuration(memory, disk, owners));

    // Assert
    assert!(failures.iter().all(Result::is_err));
}

#[test]
fn should_limit_retained_pgwire_sort_spill_owners_per_runtime() {
    // Arrange
    let config = configuration(Some("16384"), Some("65536"), Some("1")).expect("limits");
    let first = RuntimeState::new(config.limits.clone()).expect("first runtime");
    let second = RuntimeState::new(config.limits).expect("second runtime");
    let active = first
        .try_acquire_pgwire_sort_spill()
        .expect("first permit")
        .expect("enabled");

    // Act
    let blocked = first.try_acquire_pgwire_sort_spill();
    let independent = second
        .try_acquire_pgwire_sort_spill()
        .expect("independent runtime");
    drop(active);
    let released = first
        .try_acquire_pgwire_sort_spill()
        .expect("released owner");

    // Assert
    assert!(blocked.is_err());
    assert!(independent.is_some());
    assert!(released.is_some());
}

#[test]
fn should_require_persisted_local_storage_for_configured_pgwire_sort_spill() {
    // Arrange
    let config = configuration(Some("16384"), Some("65536"), Some("1")).expect("limits");

    // Act
    let rejected = Cassie::new_in_memory_with_config(config);

    // Assert
    let error = rejected
        .err()
        .expect("explicit memory mode must be refused");
    assert!(error.to_string().contains("local persisted storage"));
}

#[test]
#[cfg(unix)]
fn should_refuse_non_unicode_pgwire_sort_spill_settings() {
    // Arrange
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let read_raw = |key: &str| match key {
        MEMORY => Err(std::env::VarError::NotUnicode(OsString::from_vec(vec![
            255,
        ]))),
        DISK | OWNERS => Ok("1".to_owned()),
        _ => Err(std::env::VarError::NotPresent),
    };
    let reader = |key: &str| super::read_runtime_env_value(key, read_raw(key));

    // Act
    let embedded = CassieRuntimeConfig::from_env_reader(reader);
    let server = CassieRuntimeConfig::from_server_env_reader(reader);

    // Assert
    for error in [embedded.unwrap_err(), server.unwrap_err()] {
        assert!(matches!(
            error,
            CassieRuntimeConfigError::InvalidPgwireSortSpillLimit { key: MEMORY }
        ));
    }
}

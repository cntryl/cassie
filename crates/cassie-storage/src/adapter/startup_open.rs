use std::{num::NonZeroUsize, path::Path};

use super::{storage_config, Midge, StorageError};
use cntryl_midge::MidgeError;

/// Typed error from one attempt to open environment-selected storage.
#[doc(hidden)]
#[derive(Debug)]
pub enum EnvironmentOpenFailure {
    /// Another writer holds the lease. A crashed writer's lease expires, so
    /// a later attempt can succeed.
    LeaseHeld(StorageError),
    Terminal(StorageError),
}

impl EnvironmentOpenFailure {
    #[must_use]
    pub fn into_error(self) -> StorageError {
        match self {
            Self::LeaseHeld(error) | Self::Terminal(error) => error,
        }
    }
}

impl Midge {
    /// Reports when cloud storage can no longer serve reads under its native owner.
    #[must_use]
    pub fn cloud_writer_unavailable(&self) -> bool {
        self.write_policy == storage_config::WritePolicy::CloudBackground
            && !self.engine.is_primary_lease_healthy()
    }

    /// Reports when the primary writer lease is fenced or lost, so the engine
    /// refuses every write until the server is restarted.
    #[must_use]
    pub fn writer_fenced(&self) -> bool {
        !self.engine.is_primary_lease_healthy()
    }

    /// Reports whether environment-selected storage uses the cloud replay profile.
    #[doc(hidden)]
    #[must_use]
    pub fn environment_uses_cloud_storage() -> bool {
        storage_config::storage_mode_from(&|key| std::env::var(key).ok()) == "cloud"
    }

    /// Reports whether environment-selected storage uses a persisted local engine.
    #[doc(hidden)]
    #[must_use]
    pub fn environment_uses_local_storage() -> bool {
        storage_config::storage_mode_from(&|key| std::env::var(key).ok()) == "local"
    }

    /// Opens storage once, preserving an ordinary cloud lease conflict for server startup.
    /// # Errors
    /// Returns the configuration error or exact native open error.
    #[doc(hidden)]
    pub fn open_environment_storage(
        data_dir: &Path,
        database: &str,
        budget: Option<usize>,
        memtable: Option<usize>,
    ) -> Result<Self, EnvironmentOpenFailure> {
        Self::open_environment_storage_with_lease_loss(data_dir, database, budget, memtable, None)
    }

    /// Opens storage with an optional notification for ordinary cloud writer lease loss.
    /// # Errors
    /// Returns the configuration error or exact native open error.
    #[doc(hidden)]
    pub fn open_environment_storage_with_lease_loss(
        data_dir: &Path,
        database: &str,
        budget: Option<usize>,
        memtable: Option<usize>,
        on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, EnvironmentOpenFailure> {
        Self::open_environment_storage_with_cloud_flush_cap(
            data_dir,
            database,
            budget,
            memtable,
            None,
            on_lease_loss,
        )
    }

    /// Opens environment-selected storage with a runtime flush cap for cloud storage.
    /// # Errors
    /// Returns the configuration error or exact native open error.
    #[doc(hidden)]
    pub fn open_environment_storage_with_cloud_flush_cap(
        data_dir: &Path,
        database: &str,
        budget: Option<usize>,
        memtable: Option<usize>,
        cloud_flush_cap: Option<NonZeroUsize>,
        on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, EnvironmentOpenFailure> {
        let config = storage_config::open_config_with_environment_memory_limits(
            data_dir,
            budget,
            memtable,
            cloud_flush_cap,
            on_lease_loss,
        )
        .map_err(EnvironmentOpenFailure::Terminal)?;
        Self::open_configured_environment_storage(database, config)
    }

    /// Opens environment-selected storage with finalized native memory settings.
    /// Missing budgets select the mode defaults.
    /// # Errors
    /// Returns the configuration error or exact native open error.
    #[doc(hidden)]
    pub fn open_environment_storage_with_cloud_recovery_budget(
        data_dir: &Path,
        database: &str,
        budget: Option<usize>,
        memtable: Option<usize>,
        cloud_wal_recovery: Option<usize>,
        cloud_flush_cap: Option<NonZeroUsize>,
        on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, EnvironmentOpenFailure> {
        let config = storage_config::open_config_with_memory_limits(
            data_dir,
            budget,
            memtable,
            cloud_wal_recovery,
            cloud_flush_cap,
            on_lease_loss,
        )
        .map_err(EnvironmentOpenFailure::Terminal)?;
        Self::open_configured_environment_storage(database, config)
    }

    fn open_configured_environment_storage(
        database: &str,
        config: storage_config::StorageConfig,
    ) -> Result<Self, EnvironmentOpenFailure> {
        let handoff = config.writer_handoff.is_some();
        Self::open_with_write_policy(config.open_options, database, config.write_policy, handoff)
            .map_err(|error| classify_open_failure(error, handoff))
    }
}

fn classify_open_failure(error: StorageError, handoff: bool) -> EnvironmentOpenFailure {
    if !handoff && matches!(error, StorageError::Native(MidgeError::LeaseHeld(_))) {
        EnvironmentOpenFailure::LeaseHeld(error)
    } else {
        EnvironmentOpenFailure::Terminal(error)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        classify_open_failure, storage_config, EnvironmentOpenFailure, Midge, MidgeError,
        StorageError,
    };

    #[test]
    fn should_report_a_local_directory_another_writer_holds_as_retryable() {
        // Arrange
        let path = std::env::temp_dir().join(format!("cassie-held-{}", uuid::Uuid::new_v4()));
        let open = || {
            let config = storage_config::open_config_from(&path, &|_| None).expect("local config");
            Midge::open_configured_environment_storage("postgres", config)
        };
        let holder = open().expect("first writer");

        // Act
        let refused = open().err().expect("the first writer holds the lease");
        drop(holder);
        let reopened = open();

        // Assert
        assert!(
            matches!(refused, EnvironmentOpenFailure::LeaseHeld(_)),
            "{refused:?}"
        );
        assert!(reopened.is_ok(), "a released lease can be taken at once");
        drop(reopened);
        std::fs::remove_dir_all(&path).expect("remove fixture");
    }

    #[test]
    fn should_retry_only_a_native_lease_conflict_outside_a_handoff() {
        // Arrange
        let lease = || StorageError::Native(MidgeError::LeaseHeld("another writer".into()));

        // Act
        let ordinary = classify_open_failure(lease(), false);
        let handoff = classify_open_failure(lease(), true);
        let lookalike = classify_open_failure(StorageError::Storage(lease().to_string()), false);

        // Assert
        assert!(matches!(ordinary, EnvironmentOpenFailure::LeaseHeld(_)));
        assert!(matches!(handoff, EnvironmentOpenFailure::Terminal(_)));
        assert!(matches!(lookalike, EnvironmentOpenFailure::Terminal(_)));
    }
}

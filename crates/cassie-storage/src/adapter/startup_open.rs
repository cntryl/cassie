use std::{num::NonZeroUsize, path::Path};

use super::{storage_config, Midge, StorageError};
use cntryl_midge::{MidgeError, Storage};

/// Typed error from one attempt to open environment-selected storage.
#[doc(hidden)]
#[derive(Debug)]
pub enum EnvironmentOpenFailure {
    CloudLeaseHeld(StorageError),
    Terminal(StorageError),
}

impl EnvironmentOpenFailure {
    #[must_use]
    pub fn into_error(self) -> StorageError {
        match self {
            Self::CloudLeaseHeld(error) | Self::Terminal(error) => error,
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
        let ordinary_cloud =
            !handoff && matches!(config.open_options.storage(), Storage::Cloud { .. });
        Self::open_with_write_policy(config.open_options, database, config.write_policy, handoff)
            .map_err(|error| classify_open_failure(error, ordinary_cloud))
    }
}

fn classify_open_failure(error: StorageError, ordinary_cloud: bool) -> EnvironmentOpenFailure {
    if ordinary_cloud && matches!(error, StorageError::Native(MidgeError::LeaseHeld(_))) {
        EnvironmentOpenFailure::CloudLeaseHeld(error)
    } else {
        EnvironmentOpenFailure::Terminal(error)
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_open_failure, EnvironmentOpenFailure, MidgeError, StorageError};

    #[test]
    fn should_classify_an_ordinary_native_cloud_lease_conflict_as_retryable() {
        // Arrange
        let lease = || StorageError::Native(MidgeError::LeaseHeld("another writer".into()));

        // Act
        let ordinary_cloud = classify_open_failure(lease(), true);
        let other_mode = classify_open_failure(lease(), false);
        let lookalike = classify_open_failure(StorageError::Storage(lease().to_string()), true);

        // Assert
        assert!(matches!(
            ordinary_cloud,
            EnvironmentOpenFailure::CloudLeaseHeld(_)
        ));
        assert!(matches!(other_mode, EnvironmentOpenFailure::Terminal(_)));
        assert!(matches!(lookalike, EnvironmentOpenFailure::Terminal(_)));
    }
}

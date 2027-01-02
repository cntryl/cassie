//! Published Midge cloud-simulator controls for the delayed OTLP upload witness.

use std::path::Path;
use std::time::Duration;

use cntryl_midge::{CloudWritePolicy, OpenOptions, RuntimeMetricsSnapshot};

use super::{storage_config::WritePolicy, Midge, StorageError};

impl Midge {
    /// Open cloud-background storage with the automatic WAL seal thresholds
    /// out of reach of the fixture's small, bounded workload.
    ///
    /// # Errors
    /// Returns the native options or storage-open error.
    #[doc(hidden)]
    pub fn new_cloud_simulated_for_wal_trace_test(
        cache: &Path,
        database: &str,
        bucket: &str,
        prefix: &str,
    ) -> Result<Self, StorageError> {
        let options = OpenOptions::cloud_simulated(cache, bucket, prefix)
            .cloud_write_policy_for_testing(CloudWritePolicy {
                wal_seal_min_segment_bytes: usize::MAX,
                wal_seal_max_flush_delay: Duration::from_secs(3_600),
                wal_seal_max_pending_writes: usize::MAX,
                ..CloudWritePolicy::default()
            })
            .build()?;
        Self::open_with_write_policy(options, database, WritePolicy::CloudBackground, false)
    }

    /// Read the current sequence, buffered WAL, and cloud durability frontier.
    ///
    /// # Errors
    /// Returns the native runtime metrics error.
    #[doc(hidden)]
    pub fn cloud_wal_trace_metrics_for_test(&self) -> Result<RuntimeMetricsSnapshot, StorageError> {
        Ok(self.engine.metrics().get_runtime_metrics()?)
    }

    /// Request sealing of the segment covering an already acknowledged write.
    ///
    /// # Errors
    /// Returns the native cloud durability error.
    #[doc(hidden)]
    pub fn wait_cloud_wal_for_trace_test(
        &self,
        sequence: u64,
        timeout: Duration,
    ) -> Result<bool, StorageError> {
        Ok(self.engine.wait_cloud_durable(sequence, timeout)?)
    }
}

//! Native option readback and bounded runtime memory diagnostics. This module
//! observes the published Midge API; it does not own another storage layer.

use super::{CassieError, Midge};
use cntryl_midge::{MemoryBudget, OpenOptions, OpenOptionsBuilder, Storage};
use std::num::NonZeroUsize;
use std::time::Duration;

/// Actual built engine allocations. Numeric fields are byte counts; these are
/// configuration readbacks, not measured process memory or physical I/O.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct NativeMemoryConfiguration {
    pub mode: &'static str,
    pub total: usize,
    pub memtable_limit: usize,
    pub flush_threshold: usize,
    pub transaction_pool: usize,
    pub cloud_wal_recovery_budget_bytes: Option<usize>,
}

impl NativeMemoryConfiguration {
    pub(super) fn from_options(options: &OpenOptions) -> Self {
        Self {
            mode: match options.storage() {
                Storage::InMemory => "memory",
                Storage::Local { .. } => "local",
                Storage::Cloud { .. } => "cloud",
                Storage::CloudSimulated { .. } => "cloud-simulated",
            },
            total: options.memory_budget_bytes(),
            memtable_limit: options.memtable_size_limit(),
            flush_threshold: options.memtable_flush_threshold(),
            transaction_pool: options.transaction_memory_pool_size(),
            cloud_wal_recovery_budget_bytes: options.cloud_wal_recovery_memory_budget_bytes(),
        }
    }
}

/// Observations returned by Midge's runtime metrics facade.
#[derive(Clone, Debug, serde::Serialize)]
pub struct NativeMemoryRuntime {
    pub total_memtable_bytes: usize,
    /// Bytes in flushed or dropped generations still pinned by native readers.
    pub retired_memtable_bytes: usize,
    /// Native reservation ledger with a limit, current use, peak, and pool breakdown.
    /// An unavailable ledger is represented by `None`. These are engine
    /// reservations, distinct from Cassie query reservations and process memory.
    pub memory_budget: Option<cntryl_midge::EngineMemorySnapshot>,
    pub active_memtables: usize,
    pub immutable_memtables: usize,
    pub write_stalled: bool,
    pub active_snapshots: usize,
    pub current_sequence: u64,
    pub effective_memtable_limit: usize,
    pub effective_flush_threshold: usize,
    pub oldest_snapshot_age_seconds: u64,
    pub health: cntryl_midge::EngineHealth,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct NativeMemoryDiagnostics {
    pub configuration: NativeMemoryConfiguration,
    pub runtime: NativeMemoryRuntime,
    /// Startup observations, separate from live runtime and process memory.
    pub cloud_wal_recovery_memory: Option<cntryl_midge::CloudWalRecoveryMemorySnapshot>,
}

pub(super) fn build_options_with_limits(
    mut builder: OpenOptionsBuilder,
    budget: Option<usize>,
    memtable: Option<usize>,
) -> Result<OpenOptions, CassieError> {
    if let Some(bytes) = budget {
        builder = builder.memory_budget(MemoryBudget::Bytes(bytes));
    }
    if let Some(bytes) = memtable {
        builder = builder.with_memtable_size_limit(bytes);
    }
    let options = builder.clone().build().map_err(CassieError::from)?;
    if memtable.is_some() || !matches!(options.storage(), cntryl_midge::Storage::InMemory) {
        return Ok(options);
    }
    // Memory storage never flushes: two memtables hold all of its data. The
    // transaction and compaction pools leave them at least 70% of the budget.
    builder
        .with_memtable_size_limit(options.memory_budget_bytes() / 3)
        .build()
        .map_err(CassieError::from)
}

pub(super) fn build_cloud_options_with_flush_cap(
    builder: OpenOptionsBuilder,
    flush_cap: Option<NonZeroUsize>,
) -> Result<OpenOptions, CassieError> {
    let Some(cap) = flush_cap else {
        return builder.build().map_err(CassieError::from);
    };
    let original = builder.clone().build()?;
    if original.memtable_flush_threshold() <= cap.get() {
        return Ok(original);
    }
    builder
        .with_memtable_flush_threshold(cap.get())
        .build()
        .map_err(CassieError::from)
}

impl Midge {
    /// Resolves the published engine's automatic total without opening storage.
    /// # Errors
    /// Returns an error if Midge cannot build its default memory options.
    pub fn automatic_memory_budget_bytes() -> Result<usize, CassieError> {
        let options = OpenOptions::in_memory()
            .build()
            .map_err(CassieError::from)?;
        Ok(options.memory_budget_bytes())
    }

    /// Actual options captured immediately before opening this engine.
    #[must_use]
    pub fn native_memory_configuration(&self) -> &NativeMemoryConfiguration {
        &self.native_memory_configuration
    }

    /// Whether this engine keeps all data in process memory. Such storage has
    /// no restart to recover into, and every distinct key a family has held
    /// stays resident until that family is dropped.
    #[must_use]
    pub fn uses_memory_storage(&self) -> bool {
        self.native_memory_configuration.mode == "memory"
    }

    /// Returns the native cloud WAL replay observation from the most recent open.
    /// This does not ask the live Midge runtime for metrics.
    #[must_use]
    pub fn cloud_wal_recovery_memory(
        &self,
    ) -> Option<cntryl_midge::CloudWalRecoveryMemorySnapshot> {
        self.engine.metrics().cloud_wal_recovery_memory()
    }

    /// Bounded read of the published engine's runtime observations.
    ///
    /// # Errors
    /// Returns the native metrics error or timeout.
    #[doc(hidden)]
    pub fn native_runtime_metrics_within(
        &self,
        timeout: Duration,
    ) -> Result<cntryl_midge::RuntimeMetricsSnapshot, CassieError> {
        self.engine
            .metrics()
            .get_runtime_metrics_with_timeout(timeout)
            .map_err(CassieError::from)
    }

    /// Reads native runtime observations without writing or scanning SQL data.
    /// The published runtime request has a five-second hang guard.
    ///
    /// # Errors
    ///
    /// Returns the native metrics error or timeout; no observation is fabricated.
    pub fn native_memory_diagnostics(&self) -> Result<NativeMemoryDiagnostics, CassieError> {
        self.native_memory_diagnostics_within(Duration::from_secs(5))
    }

    /// The same observations with a `timeout` of the caller.
    ///
    /// # Errors
    ///
    /// Returns the native metrics error or timeout.
    pub fn native_memory_diagnostics_within(
        &self,
        timeout: Duration,
    ) -> Result<NativeMemoryDiagnostics, CassieError> {
        let runtime = self
            .engine
            .metrics()
            .get_runtime_metrics_with_timeout(timeout)
            .map_err(CassieError::from)?;
        Ok(NativeMemoryDiagnostics {
            configuration: self.native_memory_configuration.clone(),
            cloud_wal_recovery_memory: self.cloud_wal_recovery_memory(),
            runtime: NativeMemoryRuntime {
                total_memtable_bytes: runtime.total_memtable_bytes,
                retired_memtable_bytes: runtime.retired_memtable_bytes,
                memory_budget: runtime.memory_budget,
                active_memtables: runtime.active_memtables,
                immutable_memtables: runtime.immutable_memtables,
                write_stalled: runtime.write_stalled,
                active_snapshots: runtime.active_snapshots,
                current_sequence: runtime.current_sequence,
                effective_memtable_limit: runtime.memtable_size_limit,
                effective_flush_threshold: runtime.memtable_flush_threshold,
                oldest_snapshot_age_seconds: runtime.oldest_snapshot_age_seconds,
                health: runtime.health,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{MemoryBudget, Midge, OpenOptions};
    use crate::adapter::storage_config::WritePolicy;
    use cntryl_midge::{TransactionMode, WriteOptions};

    #[test]
    fn should_report_startup_cloud_replay_memory_separately() {
        // Arrange
        const MIB: usize = 1024 * 1024;
        let id = uuid::Uuid::new_v4().to_string();
        let directory = std::env::temp_dir().join(format!("cassie-replay-memory-{id}"));
        let options = OpenOptions::cloud_simulated(&directory, "cassie-test", id.as_str())
            .memory_budget(MemoryBudget::Bytes(192 * MIB))
            .cloud_wal_recovery_memory_budget(64 * MIB)
            .build()
            .expect("independent cloud options");
        let midge =
            Midge::open_with_write_policy(options, "postgres", WritePolicy::CloudBackground, false)
                .expect("open simulated cloud storage");

        // Act
        let startup = midge
            .cloud_wal_recovery_memory()
            .expect("native startup observation");
        let diagnostics = midge
            .native_memory_diagnostics()
            .expect("memory diagnostics");
        drop(midge);
        std::fs::remove_dir_all(directory).expect("remove cloud recovery fixture");

        // Assert
        assert_eq!(startup.allowance_bytes, 64 * MIB);
        assert!(startup.peak_accounted_bytes <= startup.allowance_bytes);
        assert_eq!(diagnostics.cloud_wal_recovery_memory, Some(startup));
        assert_eq!(diagnostics.configuration.total, 192 * MIB);
        assert_eq!(
            diagnostics.configuration.cloud_wal_recovery_budget_bytes,
            Some(64 * MIB)
        );
    }

    #[test]
    fn should_report_native_memory_while_a_dropped_memtable_is_pinned() {
        // Arrange
        const BUDGET: usize = 32 * 1024 * 1024;
        let options = OpenOptions::in_memory()
            .memory_budget(MemoryBudget::Bytes(BUDGET))
            .with_memtable_size_limit(512 * 1024)
            .build()
            .unwrap();
        let midge =
            Midge::open_with_write_policy(options, "postgres", WritePolicy::Local, false).unwrap();
        let family = midge.engine.create_column_family("diagnostics").unwrap();
        let mut write = midge
            .engine
            .begin_tx(family.id(), TransactionMode::ReadWrite)
            .unwrap();
        write.put(b"key".to_vec(), b"value".to_vec(), None).unwrap();
        write.commit(WriteOptions::buffered()).unwrap();
        let snapshot = midge
            .engine
            .begin_tx(family.id(), TransactionMode::ReadOnly)
            .unwrap();

        // Act
        midge
            .engine
            .drop_column_family_discarding_unflushed(family.id())
            .unwrap();
        let retained = serde_json::to_value(midge.native_memory_diagnostics().unwrap()).unwrap();
        drop(snapshot);
        let released = serde_json::to_value(midge.native_memory_diagnostics().unwrap()).unwrap();

        // Assert
        let runtime = &retained["runtime"];
        let retired = runtime["retired_memtable_bytes"].as_u64().unwrap();
        let ledger = &runtime["memory_budget"];
        let used = ledger["used_bytes"].as_u64().unwrap();
        let peak = ledger["peak_bytes"].as_u64().unwrap();
        let limit = ledger["limit_bytes"].as_u64().unwrap();
        assert_eq!(retained["configuration"]["mode"], "memory");
        assert_eq!(runtime["total_memtable_bytes"], 0);
        assert!(retired > 0);
        assert!(ledger["memtable_bytes"].as_u64().unwrap() >= retired);
        assert_eq!(ledger["limit_bytes"], BUDGET);
        assert!(used >= retired && used <= peak && peak <= limit);
        assert_eq!(released["runtime"]["retired_memtable_bytes"], 0);
        assert!(
            released["runtime"]["memory_budget"]["used_bytes"]
                .as_u64()
                .unwrap()
                < used
        );
    }
}

//! Bounded native observations for durability benchmarking.

use super::commit_source::{current_commit_source, CommitSource};
use super::{CassieError, Midge};
#[cfg(feature = "replay-benchmark-observation")]
use std::cell::{Cell, RefCell};
use std::time::Duration;

pub use hash_stages::HashCommitStages;
pub(super) use hash_stages::{HashCommitProbe, HashCommitStage};

/// Time spent acquiring a gate, including uncontended acquisitions. This is
/// part of the worker's operation, and excludes time holding the gate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct GateAcquisitions {
    pub acquisitions: u64,
    pub elapsed_ns: u64,
}

impl GateAcquisitions {
    fn add(&mut self, other: Self) {
        self.acquisitions = self.acquisitions.saturating_add(other.acquisitions);
        self.elapsed_ns = self.elapsed_ns.saturating_add(other.elapsed_ns);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct WorkerGates {
    pub collection: GateAcquisitions,
    pub referential: GateAcquisitions,
    pub data_epoch: GateAcquisitions,
    pub publication: GateAcquisitions,
}

impl WorkerGates {
    pub fn add(&mut self, worker: Self) {
        self.collection.add(worker.collection);
        self.referential.add(worker.referential);
        self.data_epoch.add(worker.data_epoch);
        self.publication.add(worker.publication);
    }
}

/// Engine-wide counters; these do not attribute I/O to an individual replay.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct NativeDurabilityMetrics {
    pub wal_append_count: u64,
    pub wal_fsync_count: u64,
    pub wal_encode_ns_total: u64,
    pub wal_write_syscall_ns_total: u64,
    pub wal_fsync_ns_total: u64,
    pub wal_append_ns_total: u64,
    pub wal_ledger_file_sync_attempts: u64,
    pub wal_ledger_file_syncs: u64,
    pub wal_ledger_directory_sync_attempts: u64,
    pub wal_ledger_directory_syncs: u64,
    pub wal_accounted_syncs: u64,
    pub current_sequence: u64,
    pub wal_local_durable_seq: u64,
}

impl Midge {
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

    /// Read the published Midge engine's durability counters without a write.
    /// Accounted syncs omit segment initialization, repair, and other filesystem syncs.
    ///
    /// # Errors
    ///
    /// Returns the native metrics error or timeout.
    pub fn native_durability_metrics(&self) -> Result<NativeDurabilityMetrics, CassieError> {
        let runtime = self.native_runtime_metrics_within(Duration::from_secs(5))?;
        Ok(NativeDurabilityMetrics {
            wal_append_count: runtime.wal_append_count,
            wal_fsync_count: runtime.wal_fsync_count,
            wal_encode_ns_total: runtime.wal_encode_ns_total,
            wal_write_syscall_ns_total: runtime.wal_write_syscall_ns_total,
            wal_fsync_ns_total: runtime.wal_fsync_ns_total,
            wal_append_ns_total: runtime.wal_append_ns_total,
            wal_ledger_file_sync_attempts: runtime.wal_ledger_file_sync_attempts,
            wal_ledger_file_syncs: runtime.wal_ledger_file_syncs,
            wal_ledger_directory_sync_attempts: runtime.wal_ledger_directory_sync_attempts,
            wal_ledger_directory_syncs: runtime.wal_ledger_directory_syncs,
            wal_accounted_syncs: runtime.wal_accounted_syncs,
            current_sequence: runtime.current_sequence,
            wal_local_durable_seq: runtime.wal_local_durable_seq,
        })
    }
}

#[cfg(feature = "replay-benchmark-observation")]
/// Native commit calls on the observing thread. Per-policy counters count
/// attempts, including failed or outcome-unknown calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct NativeCommitObservation {
    pub attempted: u64,
    pub first_policy: Option<&'static str>,
    pub succeeded: u64,
    pub failed: u64,
    pub outcome_unknown: u64,
    pub local_sync_attempts: u64,
    pub local_buffered_attempts: u64,
    pub cloud_async_attempts: u64,
    pub cloud_strict_attempts: u64,
    pub best_effort_attempts: u64,
    /// Attempts outside any post-write maintenance scope, such as the primary
    /// row and checkpoint commit.
    pub primary_attempts: u64,
    /// Buffered attempts outside any maintenance scope. Zero for a transaction
    /// whose own commit must be synchronous, whatever derived maintenance does.
    pub primary_buffered_attempts: u64,
    pub column_maintenance_attempts: u64,
    pub hash_maintenance_attempts: u64,
    pub time_series_maintenance_attempts: u64,
    /// Local-sync or cloud-strict attempts made inside a maintenance scope.
    pub maintenance_barrier_attempts: u64,
    /// Empty rollup-debt cleanups skipped after a confirmed buffered SQL commit.
    pub empty_rollup_cleanup_skips: u64,
}

#[cfg(feature = "replay-benchmark-observation")]
thread_local! {
    static COMMITS: Cell<Option<NativeCommitObservation>> = const { Cell::new(None) };
    static PGWIRE_WORKER: RefCell<Option<PgwireWorkerObservation>> = const { RefCell::new(None) };
    static POST_COMMIT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[cfg(all(
    feature = "replay-benchmark-observation",
    feature = "storage-test-hooks"
))]
impl Midge {
    /// Reads the active caller-thread native attempt count at a test boundary.
    #[doc(hidden)]
    #[must_use]
    pub fn native_commit_attempts_at_test_boundary(&self) -> Option<u64> {
        COMMITS.get().map(|observation| observation.attempted)
    }
}

/// Caller-thread observations for one pgwire worker operation. Native commit
/// times overlap the enclosing operation and may overlap post-commit time.
#[cfg(feature = "replay-benchmark-observation")]
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct PgwireWorkerObservation {
    pub native: NativeCommitObservation,
    pub gates: WorkerGates,
    pub native_elapsed_ns: u64,
    pub native_primary_elapsed_ns: u64,
    pub native_column_elapsed_ns: u64,
    pub native_hash_elapsed_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_hash_stages: Option<Box<HashCommitStages>>,
    pub native_time_series_elapsed_ns: u64,
    pub post_commit_calls: u64,
    pub post_commit_elapsed_ns: u64,
}

#[cfg(feature = "replay-benchmark-observation")]
struct PgwireWorkerGuard;

#[cfg(feature = "replay-benchmark-observation")]
impl Drop for PgwireWorkerGuard {
    fn drop(&mut self) {
        PGWIRE_WORKER.set(None);
    }
}

/// Observe one worker without interfering with the independent native observer.
///
/// # Panics
/// Panics if a pgwire worker observation is nested on the same thread.
#[cfg(feature = "replay-benchmark-observation")]
#[doc(hidden)]
pub fn observe_pgwire_worker<T>(operation: impl FnOnce() -> T) -> (T, PgwireWorkerObservation) {
    PGWIRE_WORKER.with_borrow_mut(|worker| {
        assert!(
            worker.is_none(),
            "pgwire worker observation cannot be nested"
        );
        *worker = Some(PgwireWorkerObservation::default());
    });
    let _guard = PgwireWorkerGuard;
    let result = operation();
    let observed = PGWIRE_WORKER
        .take()
        .expect("active pgwire worker observation");
    (result, observed)
}

pub(super) fn is_pgwire_worker_observed() -> bool {
    PGWIRE_WORKER.with_borrow(Option::is_some)
}

pub(super) fn gate_start() -> Option<std::time::Instant> {
    is_pgwire_worker_observed().then(std::time::Instant::now)
}

pub(super) fn record_gate(
    start: Option<std::time::Instant>,
    gate: impl FnOnce(&mut WorkerGates) -> &mut GateAcquisitions,
) {
    if let Some(start) = start {
        let elapsed_ns = elapsed_ns(start.elapsed());
        PGWIRE_WORKER.with_borrow_mut(|slot| {
            if let Some(worker) = slot.as_mut() {
                gate(&mut worker.gates).add(GateAcquisitions {
                    acquisitions: 1,
                    elapsed_ns,
                });
            }
        });
    }
}

#[cfg(feature = "replay-benchmark-observation")]
struct PostCommitTimer {
    started: Option<std::time::Instant>,
    active: bool,
}

#[cfg(feature = "replay-benchmark-observation")]
impl Drop for PostCommitTimer {
    fn drop(&mut self) {
        if self.active {
            POST_COMMIT_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
        if let Some(started) = self.started {
            PGWIRE_WORKER.with_borrow_mut(|slot| {
                if let Some(observed) = slot.as_mut() {
                    observed.post_commit_elapsed_ns = observed
                        .post_commit_elapsed_ns
                        .saturating_add(elapsed_ns(started.elapsed()));
                }
            });
        }
    }
}

/// Time the outermost synchronous post-commit work on an observed pgwire worker.
#[cfg(feature = "replay-benchmark-observation")]
#[doc(hidden)]
pub fn observe_pgwire_post_commit<T>(operation: impl FnOnce() -> T) -> T {
    let active = is_pgwire_worker_observed();
    let outermost = active
        && POST_COMMIT_DEPTH.with(|depth| {
            let before = depth.get();
            depth.set(before.saturating_add(1));
            before == 0
        });
    if outermost {
        PGWIRE_WORKER.with_borrow_mut(|slot| {
            let observed = slot.as_mut().expect("active pgwire worker observation");
            observed.post_commit_calls = observed.post_commit_calls.saturating_add(1);
        });
    }
    let _timer = PostCommitTimer {
        started: outermost.then(std::time::Instant::now),
        active,
    };
    operation()
}

#[cfg(feature = "replay-benchmark-observation")]
fn elapsed_ns(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(feature = "replay-benchmark-observation")]
fn update_observations(mut update: impl FnMut(&mut NativeCommitObservation)) {
    COMMITS.with(|slot| {
        if let Some(mut observed) = slot.get() {
            update(&mut observed);
            slot.set(Some(observed));
        }
    });
    PGWIRE_WORKER.with_borrow_mut(|slot| {
        if let Some(observed) = slot.as_mut() {
            update(&mut observed.native);
        }
    });
}

#[cfg(feature = "replay-benchmark-observation")]
pub(super) fn observe_empty_rollup_cleanup_skip() {
    update_observations(|observed| {
        observed.empty_rollup_cleanup_skips = observed.empty_rollup_cleanup_skips.saturating_add(1);
    });
}

#[cfg(feature = "replay-benchmark-observation")]
struct ObservationGuard;

#[cfg(feature = "replay-benchmark-observation")]
impl Drop for ObservationGuard {
    fn drop(&mut self) {
        COMMITS.set(None);
    }
}

/// Observe native commit calls made on this thread while `operation` runs.
/// Background threads, suppressed commits, and staged overlays are excluded.
/// The observed result is the native call result, before later Cassie work.
///
/// # Panics
///
/// Panics if observations are nested on the same thread, or if `operation` panics.
#[cfg(feature = "replay-benchmark-observation")]
#[doc(hidden)]
pub fn observe_native_commits<T>(operation: impl FnOnce() -> T) -> (T, NativeCommitObservation) {
    COMMITS.with(|commits| {
        assert!(
            commits.get().is_none(),
            "native commit observation cannot be nested"
        );
        commits.set(Some(NativeCommitObservation::default()));
    });
    let _guard = ObservationGuard;
    let result = operation();
    let observed = COMMITS.get().expect("active native commit observation");
    (result, observed)
}

#[cfg(feature = "replay-benchmark-observation")]
pub(super) fn observe_native_commit(
    options: cntryl_midge::WriteOptions,
    hash_probe: Option<&HashCommitProbe>,
    operation: impl FnOnce() -> Result<u64, cntryl_midge::MidgeError>,
) -> Result<u64, cntryl_midge::MidgeError> {
    let source = current_commit_source();
    update_observations(|observed| {
        observed.attempted = observed.attempted.saturating_add(1);
        let (name, count) = match options.policy() {
            cntryl_midge::DurabilityPolicy::Sync => {
                ("local_sync", &mut observed.local_sync_attempts)
            }
            cntryl_midge::DurabilityPolicy::Buffered => {
                ("local_buffered", &mut observed.local_buffered_attempts)
            }
            cntryl_midge::DurabilityPolicy::CloudAsync => {
                ("cloud_async", &mut observed.cloud_async_attempts)
            }
            cntryl_midge::DurabilityPolicy::CloudStrict => {
                ("cloud_strict", &mut observed.cloud_strict_attempts)
            }
            cntryl_midge::DurabilityPolicy::BestEffort => {
                ("best_effort", &mut observed.best_effort_attempts)
            }
        };
        *count = count.saturating_add(1);
        let source_count = match source {
            CommitSource::Primary => &mut observed.primary_attempts,
            CommitSource::ColumnMaintenance => &mut observed.column_maintenance_attempts,
            CommitSource::HashMaintenance => &mut observed.hash_maintenance_attempts,
            CommitSource::TimeSeriesMaintenance => &mut observed.time_series_maintenance_attempts,
        };
        *source_count = source_count.saturating_add(1);
        if source == CommitSource::Primary
            && matches!(options.policy(), cntryl_midge::DurabilityPolicy::Buffered)
        {
            observed.primary_buffered_attempts =
                observed.primary_buffered_attempts.saturating_add(1);
        }
        if source != CommitSource::Primary
            && matches!(
                options.policy(),
                cntryl_midge::DurabilityPolicy::Sync | cntryl_midge::DurabilityPolicy::CloudStrict
            )
        {
            observed.maintenance_barrier_attempts =
                observed.maintenance_barrier_attempts.saturating_add(1);
        }
        if observed.first_policy.is_none() {
            observed.first_policy = Some(name);
        }
    });
    let observe_worker = is_pgwire_worker_observed();
    let hash_probe = hash_probe.filter(|_| observe_worker);
    let local_frontier_before = hash_probe.map(HashCommitProbe::local_frontier);
    let started = observe_worker.then(std::time::Instant::now);
    let result = operation();
    if let Some(started) = started {
        let elapsed = elapsed_ns(started.elapsed());
        let hash_stage = hash_probe
            .zip(local_frontier_before)
            .map(|(probe, before)| probe.sample(before, elapsed));
        PGWIRE_WORKER.with_borrow_mut(|slot| {
            if let Some(observed) = slot.as_mut() {
                observed.native_elapsed_ns = observed.native_elapsed_ns.saturating_add(elapsed);
                let source_elapsed = match source {
                    CommitSource::Primary => &mut observed.native_primary_elapsed_ns,
                    CommitSource::ColumnMaintenance => &mut observed.native_column_elapsed_ns,
                    CommitSource::HashMaintenance => &mut observed.native_hash_elapsed_ns,
                    CommitSource::TimeSeriesMaintenance => {
                        &mut observed.native_time_series_elapsed_ns
                    }
                };
                *source_elapsed = source_elapsed.saturating_add(elapsed);
                if let Some((stage, sample)) = hash_stage {
                    observed
                        .native_hash_stages
                        .get_or_insert_with(Box::default)
                        .record(stage, &sample, &result);
                }
            }
        });
    }
    update_observations(|observed| match &result {
        Ok(_) => observed.succeeded = observed.succeeded.saturating_add(1),
        Err(cntryl_midge::MidgeError::OutcomeUnknown(_)) => {
            observed.outcome_unknown = observed.outcome_unknown.saturating_add(1);
        }
        Err(_) => observed.failed = observed.failed.saturating_add(1),
    });
    result
}

mod hash_stages;

#[cfg(test)]
mod tests;

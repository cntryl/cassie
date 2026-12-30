//! Asynchronous planner hints from acknowledged autocommit COPY batches.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cassie_core::catalog::scope::relation_database_name;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_storage::adapter::{Midge, NativeStatementSnapshot, QueryStorageRequest};
use parking_lot::{Condvar, Mutex, RecursiveRwLock};

use super::Cassie;
use crate::{catalog::Catalog, runtime::RuntimeState};

const MAX_PENDING: usize = 64;
const QUIET_PERIOD: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(8);

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct CopyStatistics {
    queue: Arc<RefreshQueue>,
    worker: Mutex<Option<Worker>>,
}

#[derive(Default)]
struct RefreshQueue {
    changed: Condvar,
    state: Mutex<Pending>,
    #[cfg(test)]
    pause: Mutex<Option<tests::ScanPause>>,
}

#[derive(Default)]
struct Pending {
    accepting: bool,
    jobs: VecDeque<Refresh>,
}

struct Refresh {
    collection: String,
    relation_id: u64,
    family_id: u32,
    ready: Instant,
    retry_delay: Duration,
}

struct Worker {
    cancellation: QueryCancellationHandle,
    thread: JoinHandle<()>,
}

struct RefreshSource {
    midge: Arc<Midge>,
    catalog: Catalog,
    publication: Arc<RecursiveRwLock<()>>,
    runtime: Arc<RuntimeState>,
    default_database: String,
}

struct PinnedSource {
    snapshot: Arc<NativeStatementSnapshot>,
    schema_epoch: u64,
    truncate_mark: u64,
}

enum Outcome {
    Complete,
    Retry,
}

impl CopyStatistics {
    pub(super) fn start(&self, cassie: &Cassie) {
        let mut worker = self.worker.lock();
        if worker.is_some() {
            return;
        }

        let queue = Arc::clone(&self.queue);
        let source = RefreshSource {
            midge: Arc::clone(&cassie.midge),
            catalog: cassie.publication_catalog.clone(),
            publication: Arc::clone(&cassie.catalog_publication),
            runtime: Arc::clone(&cassie.runtime),
            default_database: cassie.default_database.clone(),
        };
        let cancellation = QueryCancellationHandle::new();
        let worker_cancellation = cancellation.clone();
        self.queue.state.lock().accepting = true;

        match thread::Builder::new()
            .name("cassie-copy-statistics".into())
            .spawn(move || source.run(&queue, &worker_cancellation))
        {
            Ok(thread) => {
                *worker = Some(Worker {
                    cancellation,
                    thread,
                });
            }
            Err(error) => {
                self.queue.close();
                tracing::warn!(%error, "Could not start COPY statistics refresh");
            }
        }
    }

    pub(super) fn shutdown(&self) {
        let mut worker = self.worker.lock();
        if let Some(Worker {
            cancellation,
            thread,
        }) = worker.take()
        {
            cancellation.cancel();
            self.queue.close();
            if thread.join().is_err() {
                tracing::warn!("COPY statistics worker stopped unexpectedly");
            }
        }
    }

    pub(super) fn submit(
        &self,
        runtime: &RuntimeState,
        collection: &str,
        relation_id: u64,
        family_id: u32,
    ) {
        let Some(mut pending) = self.queue.state.try_lock() else {
            runtime.copy_refresh.refused.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if !pending.accepting || relation_id == 0 {
            runtime.copy_refresh.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let ready = Instant::now() + QUIET_PERIOD;
        if let Some(job) = pending.jobs.iter_mut().find(|job| {
            job.relation_id == relation_id
                && job.family_id == family_id
                && job.collection == collection
        }) {
            job.ready = ready;
            job.retry_delay = QUIET_PERIOD;
            runtime
                .copy_refresh
                .coalesced
                .fetch_add(1, Ordering::Relaxed);
        } else if pending.jobs.len() == MAX_PENDING {
            runtime.copy_refresh.refused.fetch_add(1, Ordering::Relaxed);
            return;
        } else {
            pending.jobs.push_back(Refresh {
                collection: collection.to_owned(),
                relation_id,
                family_id,
                ready,
                retry_delay: QUIET_PERIOD,
            });
        }
        runtime
            .copy_refresh
            .submitted
            .fetch_add(1, Ordering::Relaxed);
        drop(pending);
        self.queue.changed.notify_one();
    }
}

impl Drop for CopyStatistics {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl RefreshQueue {
    fn close(&self) {
        let mut pending = self.state.lock();
        pending.accepting = false;
        pending.jobs.clear();
        drop(pending);
        self.changed.notify_one();
    }

    fn next(&self) -> Option<Refresh> {
        let mut state = self.state.lock();
        while state.accepting {
            let Some((index, next)) = state
                .jobs
                .iter()
                .enumerate()
                .min_by_key(|(_, job)| job.ready)
            else {
                self.changed.wait(&mut state);
                continue;
            };
            let wait = next.ready.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return state.jobs.remove(index);
            }
            self.changed.wait_for(&mut state, wait);
        }
        None
    }

    fn retry(&self, runtime: &RuntimeState, mut job: Refresh) {
        let mut pending = self.state.lock();
        if !pending.accepting
            || pending.jobs.iter().any(|queued| {
                queued.relation_id == job.relation_id
                    && queued.family_id == job.family_id
                    && queued.collection == job.collection
            })
        {
            return;
        }
        if pending.jobs.len() == MAX_PENDING {
            runtime.copy_refresh.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        job.ready = Instant::now() + job.retry_delay;
        job.retry_delay = (job.retry_delay * 2).min(MAX_BACKOFF);
        pending.jobs.push_back(job);
        runtime.copy_refresh.retried.fetch_add(1, Ordering::Relaxed);
    }
}

impl RefreshSource {
    fn run(&self, queue: &RefreshQueue, cancellation: &QueryCancellationHandle) {
        while let Some(job) = queue.next() {
            if cancellation.is_canceled() {
                return;
            }
            let controls = self
                .runtime
                .query_controls_with_cancellation(Instant::now(), cancellation.clone());
            match self.refresh(&job, &controls, || {
                #[cfg(test)]
                tests::pause_scan(queue, &job.collection);
            }) {
                Ok(Outcome::Complete) => {}
                Ok(Outcome::Retry) => queue.retry(&self.runtime, job),
                Err(error) => {
                    if cancellation.is_canceled() {
                        return;
                    }
                    self.runtime.record_cardinality_unavailable();
                    tracing::debug!(%error, "COPY statistics refresh unavailable");
                }
            }
        }
    }

    fn still_needs_job(&self, job: &Refresh) -> bool {
        self.catalog.collection_storage_id(&job.collection) == Some(job.relation_id)
            && self.catalog.has_outgrown_statistics(&job.collection)
    }

    fn refresh(
        &self,
        job: &Refresh,
        controls: &QueryExecutionControls,
        before_scan: impl FnOnce(),
    ) -> Result<Outcome, cassie_runtime::CassieError> {
        let request = controls.storage_request();
        let database = relation_database_name(&job.collection)
            .unwrap_or_else(|| self.default_database.clone());
        let (schema_epoch, truncate_mark) = {
            let Some(_catalog) = self.publication.try_read() else {
                return Ok(Outcome::Retry);
            };
            if !self.still_needs_job(job) {
                return Ok(Outcome::Complete);
            }
            (self.runtime.schema_epoch(), self.midge.truncation_mark())
        };
        let pinned = PinnedSource {
            snapshot: NativeStatementSnapshot::capture(&self.midge, &database, &request, false)?,
            schema_epoch,
            truncate_mark,
        };
        if !pinned.snapshot.matches_family_id(job.family_id) {
            return Ok(Outcome::Complete);
        }

        // The only long-running work uses the pinned view with both gates free.
        before_scan();
        let Some(stats) = self.midge.collect_pinned_cardinality_stats(
            &pinned.snapshot,
            &job.collection,
            job.relation_id,
            &request,
        )?
        else {
            return Ok(Outcome::Complete);
        };
        {
            let Some(_catalog) = self.publication.try_read() else {
                return Ok(Outcome::Retry);
            };
            let gate = self.midge.collection_write_gate(&job.collection);
            let Some(_table) = gate.try_lock() else {
                return Ok(Outcome::Retry);
            };
            controls.check_interruption()?;
            if !self.still_needs_job(job) {
                return Ok(Outcome::Complete);
            }
            if pinned.schema_epoch != self.runtime.schema_epoch()
                || self
                    .midge
                    .truncated_since(job.relation_id, pinned.truncate_mark)
                || !pinned
                    .snapshot
                    .matches_current_family(&self.midge, &database)?
                || !self.midge.cardinality_source_matches(
                    &database,
                    &job.collection,
                    job.relation_id,
                    stats.get().built_generation,
                )?
            {
                return Ok(Outcome::Retry);
            }
            let (stats, _memory) = stats.into_parts();
            self.catalog
                .hydrate_cardinality_stats(&job.collection, stats);
        }
        self.runtime.record_cardinality_rebuild();
        self.runtime
            .copy_refresh
            .published
            .fetch_add(1, Ordering::Relaxed);
        Ok(Outcome::Complete)
    }
}

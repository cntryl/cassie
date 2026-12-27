use std::sync::Arc;

use cassie_runtime::cache::{CacheSettings, ExecutionResultCacheKey};
use cassie_runtime::QueryResult;

use super::RuntimeState;
use cassie_runtime::controls::QueryExecutionControls;

impl RuntimeState {
    pub(crate) const fn execution_result_cache_enabled(&self) -> bool {
        self.limits.execution_result_cache_enabled.is_enabled()
    }

    pub(crate) fn install_shared_cache_reclaimer(
        self: &Arc<Self>,
        reclaim_vector: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        if let Some(memory) = &self.shared_query_memory {
            let runtime = Arc::downgrade(self);
            memory.install_pressure_reclaimer(move || {
                let sql = runtime.upgrade().is_some_and(|runtime| {
                    let finished = runtime.finished_inputs.try_reclaim();
                    runtime.execution_result_cache.try_reclaim() || finished
                });
                reclaim_vector() || sql
            });
        }
    }

    pub(crate) fn execution_result_cache_lookup_with_controls(
        &self,
        key: &ExecutionResultCacheKey,
        controls: &QueryExecutionControls,
    ) -> Result<Option<QueryResult>, cassie_runtime::CassieError> {
        let result = self.execution_result_cache.lookup_with_controls(
            key,
            controls,
            self.shared_query_memory.is_some(),
        )?;
        if result.is_some() {
            self.record_execution_result_cache_hit();
        } else {
            self.record_execution_result_cache_miss();
        }
        Ok(result)
    }

    /// Shares the existing admitted producer view. Distinct queries must admit their own view.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    pub fn execution_result_cache_lookup(
        &self,
        key: &ExecutionResultCacheKey,
    ) -> Option<QueryResult> {
        let result = self.execution_result_cache.lookup(key);
        if result.is_some() {
            self.record_execution_result_cache_hit();
        } else {
            self.record_execution_result_cache_miss();
        }
        result
    }

    /// Retains a shared owner; optional key/container allocations may bypass the cache.
    ///
    /// # Panics
    /// Panics if the cache lock is poisoned.
    pub fn execution_result_cache_store(&self, key: &ExecutionResultCacheKey, result: QueryResult) {
        let outcome = self.execution_result_cache.store(
            key,
            result,
            CacheSettings {
                enabled: self.limits.execution_result_cache_enabled.is_enabled(),
                max_entries: self.limits.execution_result_cache_max_entries,
                max_bytes: self.limits.execution_result_cache_max_bytes,
            },
            || self.data_epoch(),
            || self.schema_epoch(),
        );
        if let Some(reason) = outcome.bypass_reason() {
            self.record_execution_result_cache_bypass(reason.as_str());
        } else if outcome.evictions() > 0 {
            self.record_execution_result_cache_eviction(outcome.evictions());
        }
    }

    /// # Panics
    /// Panics if the cache lock is poisoned.
    pub fn invalidate_execution_result_cache(&self) {
        self.execution_result_cache.invalidate();
    }

    pub(super) fn execution_result_cache_size(&self) -> (usize, usize) {
        self.execution_result_cache.size()
    }

    pub(super) fn execution_result_cache_retained_bytes(&self) -> usize {
        self.execution_result_cache.retained_bytes()
    }
}

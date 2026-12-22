use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::planner::physical::PhysicalPlan;
use cassie_runtime::cache::PlanCacheKey;

use super::{current_time_millis, L1PlanEntry, L1PlanHit, PlanCacheState, RuntimeState};

#[cfg(test)]
#[path = "cache_ownership_tests.rs"]
mod ownership_tests;
#[cfg(test)]
#[path = "plan_cache_tests.rs"]
mod plan_cache_tests;
#[cfg(test)]
#[path = "cache_state_tests.rs"]
mod tests;

impl PlanCacheState {
    fn take_recency(&mut self) -> u64 {
        let recency = self.next_recency;
        self.next_recency = self.next_recency.wrapping_add(1);
        recency
    }

    /// Moves a resident key from `previous` to a fresh, most-recent tick
    /// without cloning or searching for the key.
    fn refresh(&mut self, previous: u64) -> u64 {
        let recency = self.take_recency();
        if let Some(key) = self.order.remove(&previous) {
            self.order.insert(recency, key);
        }
        recency
    }
}

impl RuntimeState {
    /// The resident plan for `key`, unless `holds` finds that what it was
    /// planned from has changed.
    ///
    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn plan_cache_lookup(
        &self,
        key: &PlanCacheKey,
        holds: impl FnOnce(&PhysicalPlan) -> bool,
    ) -> Option<L1PlanHit> {
        // `holds` may take catalog locks, so it runs after this one is released.
        let hit = self.resident_plan(key).filter(|hit| holds(&hit.plan));
        if hit.is_some() {
            self.record_query_cache_l1_hit();
        } else {
            self.record_query_cache_l1_miss();
        }
        hit
    }

    fn resident_plan(&self, key: &PlanCacheKey) -> Option<L1PlanHit> {
        let mut cache = self.plan_cache.lock().expect("plan cache");
        let previous = cache.entries.get(key)?.recency;
        let recency = cache.refresh(previous);
        let entry = cache.entries.get_mut(key).expect("resident plan");
        entry.recency = recency;
        Some(L1PlanHit {
            plan: Arc::clone(&entry.plan),
            durable: entry.durable,
            candidate_expires_at_ms: entry.candidate_expires_at_ms,
        })
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn plan_cache_store(&self, key: PlanCacheKey, plan: Arc<PhysicalPlan>, durable: bool) {
        let max_entries = self.limits.plan_cache_entries.max(1);
        let mut cache = self.plan_cache.lock().expect("plan cache");
        let mut evictions = 0;

        if let Some(previous) = cache.entries.get(&key).map(|entry| entry.recency) {
            let recency = cache.refresh(previous);
            cache.entries.insert(
                key,
                L1PlanEntry {
                    plan,
                    durable,
                    candidate_expires_at_ms: None,
                    recency,
                },
            );
        } else {
            if cache.entries.len() >= max_entries {
                if let Some((_, oldest)) = cache.order.pop_first() {
                    if cache.entries.remove(&oldest).is_some() {
                        evictions += 1;
                    }
                }
            }

            let recency = cache.take_recency();
            cache.order.insert(recency, key.clone());
            cache.entries.insert(
                key,
                L1PlanEntry {
                    plan,
                    durable,
                    candidate_expires_at_ms: None,
                    recency,
                },
            );
        }

        drop(cache);
        self.record_plan_cache_eviction(evictions);
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn mark_plan_cache_entry_durable(&self, key: &PlanCacheKey) {
        let mut cache = self.plan_cache.lock().expect("plan cache");
        if let Some(entry) = cache.entries.get_mut(key) {
            entry.durable = true;
            entry.candidate_expires_at_ms = None;
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn mark_plan_cache_entry_candidate_pending(&self, key: &PlanCacheKey, ttl_seconds: u64) {
        if ttl_seconds == 0 {
            return;
        }

        let expires_at_ms = current_time_millis().saturating_add(ttl_seconds.saturating_mul(1000));
        let mut cache = self.plan_cache.lock().expect("plan cache");
        if let Some(entry) = cache.entries.get_mut(key) {
            if !entry.durable {
                entry.candidate_expires_at_ms = Some(expires_at_ms);
            }
        }
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn invalidate_plan_cache(&self) {
        let mut cache = self.plan_cache.lock().expect("plan cache");
        cache.entries.clear();
        cache.order.clear();
        drop(cache);
        self.invalidate_statement_cache();
        self.fulltext_index_options
            .lock()
            .expect("fulltext index options")
            .clear();
        self.record_plan_cache_invalidation();
    }

    pub fn data_epoch(&self) -> u64 {
        self.data_epoch.load(Ordering::SeqCst)
    }

    pub fn bump_data_epoch(&self) {
        self.data_epoch.fetch_add(1, Ordering::SeqCst);
        self.execution_result_cache.invalidate_database_versions();
    }

    /// Publishes a committed or recovered storage epoch.
    ///
    /// Publication is monotonic: writers to different collections commit under different
    /// gates and may publish out of order, so a late, lower epoch must never regress the
    /// runtime epoch. An advance drops the cached results that any write outdates;
    /// results of known tables carry those tables' own version instead.
    /// No caller lowers the epoch; the runtime starts at zero and open/recovery only raises it.
    pub fn set_data_epoch(&self, epoch: u64) {
        if self.data_epoch.fetch_max(epoch, Ordering::SeqCst) < epoch {
            self.execution_result_cache.invalidate_database_versions();
        }
    }

    pub fn index_feedback_epoch(&self) -> u64 {
        self.index_feedback_epoch.load(Ordering::SeqCst)
    }

    pub(super) fn bump_index_feedback_epoch(&self) {
        let epoch = self
            .index_feedback_epoch
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        self.index_feedback_epoch.store(epoch, Ordering::SeqCst);
    }

    /// # Panics
    ///
    /// Panics if the runtime metrics lock is poisoned.
    pub fn record_execution_result_cache_hit(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.execution_result_cache.hits += 1;
    }

    /// # Panics
    ///
    /// Panics if the runtime metrics lock is poisoned.
    pub fn record_execution_result_cache_miss(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.execution_result_cache.misses += 1;
    }

    /// # Panics
    ///
    /// Panics if the runtime metrics lock is poisoned.
    pub fn record_execution_result_cache_bypass(&self, reason: &str) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        *metrics
            .execution_result_cache
            .bypass_reasons
            .entry(reason.to_string())
            .or_default() += 1;
    }

    /// # Panics
    ///
    /// Panics if the runtime metrics lock is poisoned.
    pub fn record_execution_result_cache_eviction(&self, evictions: u64) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.execution_result_cache.evictions += evictions;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn plan_cache_entry_count(&self) -> usize {
        self.plan_cache.lock().expect("plan cache").entries.len()
    }
}

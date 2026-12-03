use super::RuntimeState;

impl RuntimeState {
    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_covering_index_scan(&self, rows: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.covering_indexes.scans += 1;
        metrics.covering_indexes.row_fetches_avoided += rows as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_covering_index_fallback(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.covering_indexes.fallback_scans += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_aggregate_acceleration(&self, accelerated_segments: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.aggregate_acceleration.scans += 1;
        metrics.aggregate_acceleration.accelerated_segments += accelerated_segments as u64;
    }

    /// # Panics
    ///
    /// Panics if the runtime metrics lock is poisoned.
    pub fn record_direct_aggregate_acceleration(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.aggregate_acceleration.direct_scans += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_aggregate_acceleration_row_blob_fallback(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.aggregate_acceleration.row_blob_fallbacks += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_parallel_scan(&self, workers: usize, shards: usize, rows: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.parallel_scans.scans += 1;
        metrics.parallel_scans.workers += workers as u64;
        metrics.parallel_scans.shards += shards as u64;
        metrics.parallel_scans.rows += rows as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_parallel_scan_fallback(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.parallel_scans.fallback_scans += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_parallel_scoring(&self, workers: usize, partitions: usize, rows: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.parallel_scoring.scorings += 1;
        metrics.parallel_scoring.workers += workers as u64;
        metrics.parallel_scoring.partitions += partitions as u64;
        metrics.parallel_scoring.rows += rows as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_parallel_scoring_fallback(&self) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.parallel_scoring.fallback_scorings += 1;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_parallel_aggregation(
        &self,
        workers: usize,
        partitions: usize,
        rows: usize,
        groups: usize,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.parallel_aggregation.aggregations += 1;
        metrics.parallel_aggregation.workers += workers as u64;
        metrics.parallel_aggregation.partitions += partitions as u64;
        metrics.parallel_aggregation.rows += rows as u64;
        metrics.parallel_aggregation.groups += groups as u64;
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_parallel_aggregation_fallback(&self, reason: impl Into<String>) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.parallel_aggregation.fallback_aggregations += 1;
        metrics.parallel_aggregation.last_fallback_reason = reason.into();
    }
}

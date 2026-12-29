use super::{RuntimeMetricsState, RuntimeState};

#[cfg(test)]
thread_local! {
    static INDEX_LABEL_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn set_index_label(current: &mut String, label: &str) {
    if current.as_str() == label {
        return;
    }
    #[cfg(test)]
    INDEX_LABEL_COPIES.set(INDEX_LABEL_COPIES.get() + 1);
    *current = String::from(label);
}

impl RuntimeState {
    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_read_path_collection_scan(&self, collection: &str, fields: usize, rows: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.read_paths.collection_scans += 1;
        metrics.read_paths.collection_scan_fields += fields as u64;
        metrics.read_paths.collection_scan_rows += rows as u64;
        metrics.read_paths.last_collection_scan_collection = collection.to_string();
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_read_path_point_lookup(&self, collection: &str, hit: bool) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.read_paths.point_lookup_scans += 1;
        if hit {
            metrics.read_paths.point_lookup_hits += 1;
        } else {
            metrics.read_paths.point_lookup_misses += 1;
        }
        metrics.read_paths.last_point_lookup_collection = collection.to_string();
        metrics.read_paths.last_point_lookup_hit = hit;
    }

    /// Records a read of only the rows that the indexes of `collection` name.
    ///
    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_read_path_index_candidates(&self, collection: &str, rows: usize) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.read_paths.index_candidate_reads += 1;
        metrics.read_paths.index_candidate_rows += rows as u64;
        metrics.read_paths.last_index_scan_collection = collection.to_string();
        metrics.read_paths.last_index_scan_index = String::new();
        metrics.read_paths.last_index_scan_mode = "index_candidates".to_string();
        metrics.read_paths.last_index_scan_rows = rows as u64;
    }

    pub fn record_read_path_index_seek(&self, collection: &str, rows: usize, index: &str) {
        self.record_index_read_path(collection, rows, index, "index_seek", |metrics| {
            metrics.read_paths.index_seek_scans += 1;
        });
    }

    pub fn record_read_path_prefix_scan(&self, collection: &str, rows: usize, index: &str) {
        self.record_index_read_path(collection, rows, index, "prefix_scan", |metrics| {
            metrics.read_paths.prefix_scans += 1;
        });
    }

    pub fn record_read_path_range_scan(&self, collection: &str, rows: usize, index: &str) {
        self.record_index_read_path(collection, rows, index, "range_scan", |metrics| {
            metrics.read_paths.range_scans += 1;
        });
    }

    pub fn record_read_path_ordered_bounded_scan(
        &self,
        collection: &str,
        rows: usize,
        index: &str,
    ) {
        self.record_index_read_path(collection, rows, index, "ordered_bounded_scan", |metrics| {
            metrics.read_paths.ordered_bounded_scans += 1;
            metrics.read_paths.ordered_scans += 1;
            metrics.read_paths.ordered_rows += rows as u64;
            metrics.read_paths.last_ordered_scan_collection = collection.to_string();
            metrics.read_paths.last_ordered_scan_mode = "ordered_bounded_scan".to_string();
        });
    }

    pub fn record_read_path_storage_top_k(&self, collection: &str, rows: usize) {
        self.record_ordered_read_path(collection, rows, "storage_top_k", |metrics| {
            metrics.read_paths.storage_top_k_scans += 1;
        });
    }

    pub fn record_read_path_keyset(&self, collection: &str, rows: usize) {
        self.record_ordered_read_path(collection, rows, "keyset", |metrics| {
            metrics.read_paths.keyset_scans += 1;
        });
    }

    pub fn record_read_path_degraded_offset(&self, collection: &str, rows: usize) {
        self.record_ordered_read_path(collection, rows, "degraded_offset", |metrics| {
            metrics.read_paths.degraded_offset_scans += 1;
        });
    }

    pub fn record_read_path_heap_top_k(&self, collection: &str, rows: usize) {
        self.record_ordered_read_path(collection, rows, "heap_top_k", |metrics| {
            metrics.read_paths.heap_top_k_scans += 1;
        });
    }

    pub fn record_read_path_column_vector_top_k(&self, collection: &str, rows: usize) {
        self.record_ordered_read_path(collection, rows, "column_vector_top_k", |metrics| {
            metrics.read_paths.column_vector_top_k_scans += 1;
        });
    }

    fn record_ordered_read_path<F>(&self, collection: &str, rows: usize, mode: &str, update: F)
    where
        F: FnOnce(&mut RuntimeMetricsState),
    {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.read_paths.ordered_scans += 1;
        metrics.read_paths.ordered_rows += rows as u64;
        metrics.read_paths.last_ordered_scan_collection = collection.to_string();
        metrics.read_paths.last_ordered_scan_mode = mode.to_string();
        update(&mut metrics);
    }

    fn record_index_read_path<F>(
        &self,
        collection: &str,
        rows: usize,
        index: &str,
        mode: &str,
        update: F,
    ) where
        F: FnOnce(&mut RuntimeMetricsState),
    {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        set_index_label(
            &mut metrics.read_paths.last_index_scan_collection,
            collection,
        );
        set_index_label(&mut metrics.read_paths.last_index_scan_index, index);
        set_index_label(&mut metrics.read_paths.last_index_scan_mode, mode);
        metrics.read_paths.last_index_scan_rows = rows as u64;
        update(&mut metrics);
    }
}

#[cfg(test)]
mod tests {
    use super::{RuntimeState, INDEX_LABEL_COPIES};

    /// Refs #1864
    #[test]
    fn should_copy_only_changed_index_labels_while_counting_every_seek() {
        // Arrange
        let runtime = RuntimeState::new(crate::config::CassieRuntimeLimits::default()).unwrap();
        let long = "long_identifier".repeat(8);
        runtime.record_read_path_index_seek(&long, 3, "by_id");
        INDEX_LABEL_COPIES.take();

        // Act
        runtime.record_read_path_index_seek(&long, 1, "by_id");
        let repeated = INDEX_LABEL_COPIES.take();
        runtime.record_read_path_index_seek("t", 0, "by_id");
        let revised = INDEX_LABEL_COPIES.take();
        let paths = runtime.snapshot().read_paths;

        // Assert
        assert_eq!(repeated, 0);
        assert_eq!(revised, 1);
        assert_eq!(paths.index_seek_scans, 3);
        assert_eq!(paths.last_index_scan_collection, "t");
        assert_eq!(paths.last_index_scan_index, "by_id");
        assert_eq!(paths.last_index_scan_mode, "index_seek");
        assert_eq!(paths.last_index_scan_rows, 0);
    }
}

/// What one graph read counted; recorded once when its traversal ends.
#[derive(Debug, Clone, Copy, Default)]
pub struct GraphReadCounts {
    pub index_entries: u64,
    pub row_fetches: u64,
    pub full_rows: u64,
    pub overlay_changes: u64,
    pub cache_hits: u64,
    pub validation_rows: u64,
    pub frontier_peak: u64,
    /// Distinct edges admitted into the statement's adjacency (far endpoint existing).
    pub edges_admitted: u64,
    /// Vertex-side neighborhood expansions the lazy store performed.
    pub neighborhoods: u64,
}

impl RuntimeState {
    /// Forces every graph read onto the exact full-read path. Used by equivalence tests and
    /// as an operator escape hatch.
    pub fn set_graph_exact_reads(&self, exact: bool) {
        self.graph_exact_reads
            .store(exact, std::sync::atomic::Ordering::SeqCst);
    }

    #[must_use]
    pub fn graph_exact_reads(&self) -> bool {
        self.graph_exact_reads
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub fn record_graph_reads(&self, counts: GraphReadCounts) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let paths = &mut metrics.read_paths;
        paths.graph_index_entries += counts.index_entries;
        paths.graph_row_fetches += counts.row_fetches;
        paths.graph_full_rows += counts.full_rows;
        paths.graph_overlay_changes += counts.overlay_changes;
        paths.graph_cache_hits += counts.cache_hits;
        paths.graph_validation_rows += counts.validation_rows;
        paths.graph_last_frontier_peak = counts.frontier_peak;
        paths.graph_edges_admitted += counts.edges_admitted;
        paths.graph_neighborhoods_expanded += counts.neighborhoods;
    }

    pub(crate) fn record_graph_weight_validation(
        &self,
        elapsed: std::time::Duration,
        index_probes: u64,
        full_scans: u64,
    ) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let paths = &mut metrics.read_paths;
        paths.graph_weight_validation_ns = paths
            .graph_weight_validation_ns
            .saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
        paths.graph_weight_validation_index_probes += index_probes;
        paths.graph_weight_validation_full_scans += full_scans;
    }

    pub(crate) fn record_graph_weight_search(&self, elapsed: std::time::Duration) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let paths = &mut metrics.read_paths;
        paths.graph_weight_search_ns = paths
            .graph_weight_search_ns
            .saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    }

    /// Records, for the latest joined `GRAPH_TABLE`, each pattern's edge hops and
    /// selected paths in pattern order.
    ///
    /// # Panics
    ///
    /// Panics if the runtime metrics lock is poisoned.
    pub fn record_graph_branches(&self, expansions: Vec<u64>, paths: Vec<u64>) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        metrics.read_paths.graph_last_branch_expansions = expansions;
        metrics.read_paths.graph_last_branch_paths = paths;
    }
}

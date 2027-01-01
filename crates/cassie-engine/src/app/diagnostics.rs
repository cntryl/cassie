use super::Cassie;
use cassie_storage::adapter::FileSizeReport;

/// The storage condition readiness reports, most severe first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StorageHealth {
    RecoveryRequired,
    CloudUnavailable,
    /// The writer lease is fenced: every write fails until a restart, so an
    /// orchestrator must see the server as not ready and replace it.
    WriterFenced,
    Writable,
}

/// The reported status and whether the server is ready.
fn readiness(started: bool, storage: StorageHealth) -> (&'static str, bool) {
    match storage {
        StorageHealth::RecoveryRequired => ("recovery_required", false),
        StorageHealth::CloudUnavailable => ("storage_unavailable", false),
        StorageHealth::WriterFenced => ("storage_fenced", false),
        StorageHealth::Writable if started => ("ok", true),
        StorageHealth::Writable => ("starting", false),
    }
}

impl Cassie {
    #[must_use]
    pub fn health(&self) -> serde_json::Value {
        let storage = if self.check_storage_recovery_required().is_err() {
            StorageHealth::RecoveryRequired
        } else if self.midge.cloud_writer_unavailable() {
            StorageHealth::CloudUnavailable
        } else if self.midge.writer_fenced() {
            StorageHealth::WriterFenced
        } else {
            StorageHealth::Writable
        };
        let (status, ready) = readiness(self.is_started(), storage);
        serde_json::json!({
            "status": status,
            "ready": ready,
            "collections": self.catalog.registered_collection_count(),
            "version": env!("CARGO_PKG_VERSION")
        })
    }

    /// Forces every `GRAPH_TABLE` read onto the exact full read of its mapped tables instead
    /// of the lazy indexed expansion. Both return identical results; equivalence tests and
    /// operators use this to compare them.
    pub fn set_graph_exact_reads(&self, exact: bool) {
        self.runtime.set_graph_exact_reads(exact);
    }

    #[must_use]
    pub fn metrics(&self) -> serde_json::Value {
        let snapshot = self.runtime.snapshot();
        let mut storage = serde_json::to_value(snapshot.storage).unwrap_or_default();
        storage["repeatable_read_history"] =
            serde_json::json!(self.midge.repeatable_history_memory_status());
        storage["lane_cache"] = serde_json::json!(self.midge.lane_cache_metrics());
        storage["row_cache"] = serde_json::json!(self.midge.row_cache_metrics());
        storage["index_probe_cache"] = serde_json::json!(self.midge.index_probe_cache_metrics());
        let mut column_batches = serde_json::to_value(snapshot.column_batches).unwrap_or_default();
        let column_batch_operational = self.midge.column_batch_operational_metrics();
        if let (Some(column_batches), Some(operational)) = (
            column_batches.as_object_mut(),
            column_batch_operational.as_object(),
        ) {
            column_batches.extend(operational.clone());
        }
        let mut search = serde_json::to_value(snapshot.search).unwrap_or_default();
        if let (Some(search), Some(maintenance)) = (
            search.as_object_mut(),
            self.midge.fulltext_maintenance_metrics().as_object(),
        ) {
            search.extend(maintenance.clone());
        }
        let mut vector = serde_json::to_value(snapshot.vector).unwrap_or_default();
        if let (Some(vector), Some(maintenance)) = (
            vector.as_object_mut(),
            self.midge.vector_index_maintenance_metrics().as_object(),
        ) {
            vector.extend(maintenance.clone());
        }
        let memory = self.memory_metrics();
        // The file list has no timeout of its own, so a storage engine that did
        // not answer in time above is not asked again.
        let capacity = if memory["storage"].is_null() {
            FileSizeReport::unavailable("the storage engine did not answer in time")
        } else {
            self.midge.file_size_report()
        };
        serde_json::json!({
            "uptime_seconds": snapshot.runtime.uptime_seconds,
            "running_queries": snapshot.runtime.running_queries,
            "ready": self.is_started(),
            "auth_user": &self.auth_user,
            "runtime": snapshot.runtime,
            "data_epoch": self.runtime.data_epoch(),
            "query": snapshot.query,
            "transactions": { "unique_waiters": self.transaction_unique_waits.waiting_count() },
            "rest": snapshot.rest,
            "pgwire": snapshot.pgwire,
            "search": search,
            "vector": vector,
            "vector_filtered": snapshot.vector_filtered,
            "hybrid": snapshot.hybrid,
            "storage": storage,
            "memory": memory,
            "plan_cache": snapshot.plan_cache,
            "query_cache": snapshot.query_cache,
            "execution_result_cache": snapshot.execution_result_cache,
            "finished_inputs": self.runtime.finished_inputs.metrics(),
            "cardinality": snapshot.cardinality,
            "feedback": snapshot.feedback,
            "adaptive_candidates": snapshot.adaptive_candidates,
            "joins": snapshot.joins,
            "covering_indexes": snapshot.covering_indexes,
            "column_batches": column_batches,
            "time_series": snapshot.time_series,
            "aggregate_acceleration": snapshot.aggregate_acceleration,
            "parallel_scans": snapshot.parallel_scans,
            "parallel_scoring": snapshot.parallel_scoring,
            "parallel_aggregation": snapshot.parallel_aggregation,
            "rollups": snapshot.rollups,
            "projections": snapshot.projections,
            "retention": snapshot.retention,
            "read_paths": snapshot.read_paths,
            "capacity": capacity,
        })
    }
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;

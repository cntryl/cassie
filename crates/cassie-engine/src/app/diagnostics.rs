use super::Cassie;

/// What readiness depends on.
struct StorageHealth {
    started: bool,
    recovery_required: bool,
    cloud_unavailable: bool,
    /// The writer lease is fenced: every write fails until a restart, so an
    /// orchestrator must see the server as not ready and replace it.
    writer_fenced: bool,
}

/// The reported status and whether the server is ready.
fn readiness(health: &StorageHealth) -> (&'static str, bool) {
    if health.recovery_required {
        ("recovery_required", false)
    } else if health.cloud_unavailable {
        ("storage_unavailable", false)
    } else if health.writer_fenced {
        ("storage_fenced", false)
    } else if health.started {
        ("ok", true)
    } else {
        ("starting", false)
    }
}

impl Cassie {
    #[must_use]
    pub fn health(&self) -> serde_json::Value {
        let (status, ready) = readiness(&StorageHealth {
            started: self.is_started(),
            recovery_required: self.check_storage_recovery_required().is_err(),
            cloud_unavailable: self.midge.cloud_writer_unavailable(),
            writer_fenced: self.midge.writer_fenced(),
        });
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
            "plan_cache": snapshot.plan_cache,
            "query_cache": snapshot.query_cache,
            "execution_result_cache": snapshot.execution_result_cache,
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
            "capacity": self.midge.capacity_report(),
        })
    }
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;

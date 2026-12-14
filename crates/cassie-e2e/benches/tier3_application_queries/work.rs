//! Counters for one successful statement on a private, serial benchmark instance.

use cassie::runtime::RuntimeMetricsSnapshot;
use cassie_core::request::RequestMemory;
use serde_json::{json, Value};

// Select cumulative fields explicitly. Gauges and last-operation labels must
// never participate in subtraction.
macro_rules! counters {
    ($before:expr, $after:expr; $($field:ident),+ $(,)?) => {{
        let prior = &$before;
        let current = &$after;
        let mut counts = serde_json::Map::new();
        $(
            let value = current.$field.checked_sub(prior.$field)
                .ok_or(concat!("counter reset: ", stringify!($field)))?;
            counts.insert(stringify!($field).into(), Value::from(value));
        )+
        Value::Object(counts)
    }};
}

pub(super) fn delta(
    before: &RuntimeMetricsSnapshot,
    after: &RuntimeMetricsSnapshot,
    memory: &RequestMemory,
    result_bytes: usize,
) -> Result<Value, &'static str> {
    if after.query.count.checked_sub(before.query.count) != Some(1)
        || after.query.errors_total != before.query.errors_total
    {
        return Err("expected exactly one successful embedded request");
    }
    if after.execution_result_cache.hits != 0 || after.execution_result_cache.entries != 0 {
        return Err("unexpected SQL result-cache use");
    }
    let read_paths = counters!(before.read_paths, after.read_paths;
        collection_scans, collection_scan_rows, collection_scan_fields,
        point_lookup_scans, point_lookup_hits, point_lookup_misses,
        index_seek_scans, prefix_scans, range_scans, ordered_scans, ordered_rows,
        ordered_bounded_scans, storage_top_k_scans, keyset_scans, heap_top_k_scans,
        column_vector_top_k_scans,
    );
    // Aggregates and column access can read storage without a row scan;
    // without these, such a query shows reads and no access path.
    let aggregate_acceleration = counters!(before.aggregate_acceleration, after.aggregate_acceleration;
        scans, accelerated_segments, decoded_fallback_segments, row_blob_fallbacks,
        direct_scans, direct_row_id_chunks, direct_materialized_values,
    );
    let column_batches = counters!(before.column_batches, after.column_batches;
        scans, row_fetches_avoided, fallback_scans, decode_fallbacks, segments_read,
        chunks_read, physical_bytes_total, logical_bytes_total, predicate_values,
        selected_rows, materialized_values, skipped_segments, row_blob_fetches,
    );
    let joins = counters!(before.joins, after.joins;
        executions, merge_joins, vectorized_joins, scalar_joins, fallback_joins,
        left_input_rows_total, right_input_rows_total, matched_rows_total, output_rows_total,
    );
    let joined = after.joins.executions > before.joins.executions;
    // A last-fallback label belongs to this statement only when its
    // fallback counter moved during it.
    let mut fallback_reasons = serde_json::Map::new();
    for (name, moved, reason) in [
        (
            "parallel_aggregation",
            after.parallel_aggregation.fallback_aggregations
                > before.parallel_aggregation.fallback_aggregations,
            &after.parallel_aggregation.last_fallback_reason,
        ),
        (
            "column_batches",
            after.column_batches.fallback_scans > before.column_batches.fallback_scans,
            &after.column_batches.last_fallback_reason,
        ),
        (
            "time_series",
            after.time_series.fallback_scans > before.time_series.fallback_scans,
            &after.time_series.last_fallback_reason,
        ),
        (
            "rollups",
            after.rollups.fallback_scans > before.rollups.fallback_scans,
            &after.rollups.last_fallback_reason,
        ),
        (
            "joins",
            after.joins.fallback_joins > before.joins.fallback_joins,
            &after.joins.last_fallback_reason,
        ),
    ] {
        if moved {
            fallback_reasons.insert(name.into(), Value::from(reason.as_str()));
        }
    }
    Ok(json!({
        "query": counters!(before.query, after.query; count, rows_returned_total),
        "read_paths": read_paths,
        "aggregate_acceleration": aggregate_acceleration,
        "column_batches": column_batches,
        "covering_indexes": counters!(before.covering_indexes, after.covering_indexes;
            scans, row_fetches_avoided, fallback_scans),
        "time_series": counters!(before.time_series, after.time_series;
            scans, bucket_native_hits, fallback_scans, rows, buckets_scanned,
            buckets_skipped, index_entries_scanned, row_point_fetches),
        "parallel_scans": counters!(before.parallel_scans, after.parallel_scans;
            scans, fallback_scans, workers, shards, rows),
        "parallel_aggregation": counters!(before.parallel_aggregation, after.parallel_aggregation;
            aggregations, fallback_aggregations, workers, partitions, rows, groups),
        "rollups": counters!(before.rollups, after.rollups;
            rewrite_hits, fallback_scans, stale_fallbacks),
        "storage_data": counters!(before.storage.data, after.storage.data; reads, writes, errors),
        "joins": joins,
        "join_strategy": joined.then_some(after.joins.last_strategy.as_str()),
        "fallback_reasons": fallback_reasons,
        "join_strategy_scope": joined.then_some("last_within_statement"),
        "plan_cache": counters!(before.plan_cache, after.plan_cache; hits, misses, evictions, invalidations),
        "query_cache": counters!(before.query_cache, after.query_cache; l1_hits, l2_hits, l1_misses, l2_misses),
        "execution_result_cache": counters!(
            before.execution_result_cache, after.execution_result_cache; hits, misses, evictions
        ),
        "query_memory": {
            "budget_bytes": memory.budget(),
            "peak_bytes": memory.peak_bytes(),
            "result_bytes": result_bytes,
            "after_drop_bytes": memory.current_bytes(),
        },
    }))
}

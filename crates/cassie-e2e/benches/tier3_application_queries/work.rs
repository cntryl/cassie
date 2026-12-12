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
    );
    let joins = counters!(before.joins, after.joins;
        executions, merge_joins, vectorized_joins, scalar_joins, fallback_joins,
        left_input_rows_total, right_input_rows_total, matched_rows_total, output_rows_total,
    );
    let joined = after.joins.executions > before.joins.executions;
    Ok(json!({
        "query": counters!(before.query, after.query; count, rows_returned_total),
        "read_paths": read_paths,
        "storage_data": counters!(before.storage.data, after.storage.data; reads, writes, errors),
        "joins": joins,
        "join_strategy": joined.then_some(after.joins.last_strategy.as_str()),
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

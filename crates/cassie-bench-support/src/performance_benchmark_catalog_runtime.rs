//! Runtime operations and compositions use the existing Cargo benchmark owners.
use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernel {
    ($access:literal, $workload:literal) => {
        scenario!(
            concat!("perf.kernel.", $workload),
            "core_read",
            $access,
            "tier1_hotpath_runtime",
            $workload,
            "micro",
            0,
            Tier1,
            Micro,
            Kernel,
            "operation",
            Disabled,
            None,
            None
        )
    };
}

macro_rules! subsystem {
    ($access:literal, $workload:literal, $rows:literal, $unit:literal) => {
        scenario!(
            concat!("perf.runtime.", $workload, ".", $rows),
            "core_read",
            $access,
            "tier2_subsystem_runtime",
            $workload,
            stringify!($rows),
            $rows,
            Tier2,
            Counted,
            Subsystem,
            $unit,
            Disabled,
            None,
            None
        )
    };
}

pub const KERNELS: &[PerformanceBenchmarkScenario] = &[
    kernel!("diagnostics", "runtime_descriptor_cancel"),
    kernel!("diagnostics", "runtime_descriptor_execution"),
    kernel!("diagnostics", "runtime_descriptor_long"),
    kernel!("diagnostics", "runtime_descriptor_conflict"),
    kernel!("diagnostics", "runtime_diagnostic_detail"),
    kernel!("diagnostics", "runtime_retryable_storage"),
    kernel!("result_rendering", "runtime_column_text"),
    kernel!("result_rendering", "runtime_column_enum_array"),
    kernel!("result_rendering", "runtime_native_numeric_bound"),
    kernel!("result_rendering", "runtime_native_timestamp_bound"),
    kernel!("result_rendering", "runtime_native_real_bound"),
    kernel!("result_rendering", "runtime_clone_result"),
    kernel!("cache_identity", "runtime_hash_scalars"),
    kernel!("cache_identity", "runtime_hash_text"),
    kernel!("cache_identity", "runtime_hash_vector"),
    kernel!("cache_identity", "runtime_hash_array"),
    kernel!("cache_identity", "runtime_hash_json"),
    kernel!("cache_identity", "runtime_hash_typed"),
    kernel!("cache_identity", "runtime_parameter_shape"),
    kernel!("cache_identity", "runtime_plan_key_hash"),
    kernel!("cache_identity", "runtime_cache_hit"),
    kernel!("cache_identity", "runtime_cache_miss"),
    kernel!("query_memory", "runtime_numeric_input_radix"),
    kernel!("query_memory", "runtime_numeric_input_exponent"),
    kernel!("query_memory", "runtime_query_reserve"),
    kernel!("query_memory", "runtime_query_refusal"),
    kernel!("request_controls", "runtime_lane_fast"),
    kernel!("request_controls", "runtime_lane_due"),
    kernel!("request_controls", "runtime_lane_expired"),
    kernel!("request_controls", "runtime_lane_canceled"),
    kernel!("request_controls", "runtime_rest_deadline"),
    kernel!("request_controls", "runtime_statement_read"),
    kernel!("request_controls", "runtime_worker_acquire"),
    kernel!("request_controls", "runtime_worker_denied"),
    kernel!("request_controls", "runtime_storage_counter"),
    kernel!("cache_identity", "runtime_cache_recent"),
    kernel!("cache_identity", "runtime_cache_oldest"),
    kernel!("runtime_json", "runtime_json_raw_utf8"),
    kernel!("runtime_json", "runtime_json_raw_escaped"),
    kernel!("runtime_json", "runtime_json_raw_invalid"),
    kernel!("runtime_json", "runtime_jsonb_number_plain"),
    kernel!("runtime_json", "runtime_jsonb_number_exponent"),
    kernel!("runtime_json", "runtime_jsonb_number_overflow"),
    kernel!("runtime_json", "runtime_json_count"),
    kernel!("runtime_json", "runtime_json_serialize"),
    kernel!("runtime_json", "runtime_json_estimate"),
];

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystem!("result_rendering", "runtime_plain_mixed", 8, "result_row"),
    subsystem!("result_rendering", "runtime_plain_mixed", 128, "result_row"),
    subsystem!(
        "result_rendering",
        "runtime_plain_mixed",
        1024,
        "result_row"
    ),
    subsystem!("result_rendering", "runtime_plain_wide", 8, "result_row"),
    subsystem!("result_rendering", "runtime_plain_wide", 128, "result_row"),
    subsystem!("result_rendering", "runtime_plain_wide", 1024, "result_row"),
    subsystem!("result_rendering", "runtime_typed_numeric", 8, "result_row"),
    subsystem!(
        "result_rendering",
        "runtime_typed_numeric",
        128,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_typed_numeric",
        1024,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_typed_temporal",
        8,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_typed_temporal",
        128,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_typed_temporal",
        1024,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_complex_result",
        8,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_complex_result",
        128,
        "result_row"
    ),
    subsystem!(
        "result_rendering",
        "runtime_complex_result",
        1024,
        "result_row"
    ),
    subsystem!("result_rendering", "runtime_exposure_shared", 128, "batch"),
    subsystem!("result_rendering", "runtime_exposure_foreign", 128, "batch"),
    subsystem!("result_rendering", "runtime_rebuild_result", 128, "batch"),
    subsystem!("query_memory", "runtime_accounted_rows", 128, "batch"),
    subsystem!(
        "request_controls",
        "runtime_statement_snapshot",
        128,
        "batch"
    ),
    subsystem!("cache_identity", "runtime_cache_lru", 128, "batch"),
    subsystem!("cache_identity", "runtime_cache_reclaim", 128, "batch"),
    subsystem!("cache_identity", "runtime_cache_capacity", 128, "batch"),
    subsystem!("diagnostics", "runtime_typed_denied", 1, "batch"),
    subsystem!("diagnostics", "runtime_result_canceled", 1, "batch"),
    subsystem!("diagnostics", "runtime_explain_denied", 1, "batch"),
    subsystem!("diagnostics", "runtime_numeric_diagnostic", 1, "batch"),
    subsystem!("request_controls", "runtime_metric_overflow", 512, "batch"),
    subsystem!("runtime_json", "runtime_json_owned_values", 8, "batch"),
    subsystem!("runtime_json", "runtime_json_owned_values", 128, "batch"),
    subsystem!("runtime_json", "runtime_json_owned_values", 1024, "batch"),
    subsystem!("runtime_json", "runtime_json_reserved_values", 8, "batch"),
    subsystem!("runtime_json", "runtime_json_reserved_values", 128, "batch"),
    subsystem!(
        "runtime_json",
        "runtime_json_reserved_values",
        1024,
        "batch"
    ),
    subsystem!("runtime_json", "runtime_jsonb_canonical", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_canonical", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_canonical", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_compare", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_compare", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_compare", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_inspect", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_inspect", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_inspect", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_object_keys", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_object_keys", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_object_keys", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_object_keys_map", 8, "batch"),
    subsystem!(
        "runtime_json",
        "runtime_jsonb_object_keys_map",
        128,
        "batch"
    ),
    subsystem!(
        "runtime_json",
        "runtime_jsonb_object_keys_map",
        1024,
        "batch"
    ),
    subsystem!("runtime_json", "runtime_jsonb_path", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_path", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_path", 1024, "batch"),
    subsystem!("runtime_json", "runtime_json_binary_copy", 8, "batch"),
    subsystem!("runtime_json", "runtime_json_binary_copy", 128, "batch"),
    subsystem!("runtime_json", "runtime_json_binary_copy", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_binary_copy", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_binary_copy", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_binary_copy", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_array_copy", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_array_copy", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_array_copy", 1024, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_array_compact", 8, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_array_compact", 128, "batch"),
    subsystem!("runtime_json", "runtime_jsonb_array_compact", 1024, "batch"),
    subsystem!("runtime_json", "runtime_json_refuse", 8, "batch"),
    subsystem!("runtime_json", "runtime_json_cancel", 8, "batch"),
    subsystem!("runtime_json", "runtime_json_invalid", 8, "batch"),
];

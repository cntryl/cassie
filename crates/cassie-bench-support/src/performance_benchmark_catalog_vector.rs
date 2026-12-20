//! Vector kernels and subsystem workloads use the existing Cargo benchmark owners.
use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernel {
    ($access:literal, $workload:literal, $unit:literal) => {
        scenario!(
            concat!("perf.kernel.", $workload),
            "vector",
            $access,
            "tier1_hotpath_vector_distance",
            $workload,
            "micro",
            0,
            Tier1,
            Micro,
            Kernel,
            $unit,
            Disabled,
            None,
            None
        )
    };
}

macro_rules! subsystem {
    ($access:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal) => {
        scenario!(
            concat!("perf.vector.", $workload, ".", $scale),
            "vector",
            $access,
            "tier2_subsystem_vector",
            $workload,
            $scale,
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
    kernel!("vector_distance", "vector_l2_scalar7", "distance"),
    kernel!("vector_distance", "vector_l2_simd8", "distance"),
    kernel!("vector_distance", "vector_l2_tail9", "distance"),
    kernel!("vector_distance", "vector_l2_wide1536", "distance"),
    kernel!("vector_distance", "vector_l2_mismatch", "distance"),
    kernel!("vector_distance", "vector_dot_scalar7", "distance"),
    kernel!("vector_distance", "vector_dot_simd8", "distance"),
    kernel!("vector_distance", "vector_dot_tail9", "distance"),
    kernel!("vector_distance", "vector_dot_wide1536", "distance"),
    kernel!("vector_distance", "vector_dot_mismatch", "distance"),
    kernel!("vector_distance", "vector_cosine_scalar7", "distance"),
    kernel!("vector_distance", "vector_cosine_simd8", "distance"),
    kernel!("vector_distance", "vector_cosine_tail9", "distance"),
    kernel!("vector_distance", "vector_cosine_wide1536", "distance"),
    kernel!("vector_distance", "vector_cosine_mismatch", "distance"),
    kernel!("vector_distance", "vector_cosine_zero", "distance"),
    kernel!("vector_distance", "vector_l2_extreme", "distance"),
    kernel!(
        "vector_normalized",
        "vector_cosine_normalized384",
        "distance"
    ),
    kernel!("vector_normalized", "vector_dot_normalized384", "distance"),
    kernel!("vector_normalized", "vector_normalize_small7", "operation"),
    kernel!("vector_normalized", "vector_normalize_wide384", "operation"),
    kernel!(
        "vector_normalized",
        "vector_normalize_wide1536",
        "operation"
    ),
    kernel!("vector_normalized", "vector_normalize_zero", "operation"),
    kernel!("vector_normalized", "vector_normalize_invalid", "operation"),
    kernel!("vector_coordinates", "vector_narrow_finite", "operation"),
    kernel!("vector_coordinates", "vector_narrow_midpoint", "operation"),
    kernel!("vector_coordinates", "vector_narrow_rejected", "operation"),
    kernel!(
        "vector_coordinates",
        "vector_denormalize_finite",
        "operation"
    ),
    kernel!(
        "vector_coordinates",
        "vector_denormalize_clamp",
        "operation"
    ),
    kernel!("vector_coordinates", "vector_finite_copy", "operation"),
    kernel!("vector_coordinates", "vector_finite_rejected", "operation"),
    kernel!("vector_source_identity", "vector_source_fingerprint", "key"),
    kernel!("vector_source_identity", "vector_record_fingerprint", "key"),
    kernel!(
        "vector_index_options",
        "vector_index_options_hnsw",
        "operation"
    ),
    kernel!(
        "vector_index_options",
        "vector_index_options_ivfflat",
        "operation"
    ),
];

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "64-shuffled",
        64,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-shuffled",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-ascending",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-descending",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-ties",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-ordered-prefix",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-k0",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-k1",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-k511",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "1024-k512",
        1024,
        "candidate"
    ),
    subsystem!(
        "vector_bruteforce",
        "vector_top_k_order",
        "2048-shuffled",
        2048,
        "candidate"
    ),
    subsystem!("vector_hnsw", "vector_hnsw_build", "32-build", 32, "batch"),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_build",
        "128-build",
        128,
        "batch"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_search",
        "128-graph",
        128,
        "query"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_controlled",
        "128-loaded",
        128,
        "query"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_controlled",
        "512-loaded",
        512,
        "query"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_controlled_refusal",
        "128-budget",
        128,
        "request"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_controlled_refusal",
        "128-canceled",
        128,
        "request"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_maintain",
        "128-insert",
        128,
        "operation"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_maintain",
        "128-replace",
        128,
        "operation"
    ),
    subsystem!(
        "vector_hnsw",
        "vector_hnsw_maintain",
        "128-remove",
        128,
        "operation"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_probe",
        "64-l2-8lists",
        64,
        "probe"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_probe",
        "1024-l2-64lists",
        1024,
        "probe"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_probe",
        "1024-l2-256lists",
        1024,
        "probe"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_probe",
        "1024-ip-64lists",
        1024,
        "probe"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_probe_fallback",
        "1024-ip-no-bounds",
        1024,
        "request"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_validate",
        "1024-full",
        1024,
        "batch"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_validate",
        "1024-stale",
        1024,
        "batch"
    ),
    subsystem!(
        "vector_ivfflat",
        "vector_ivf_validate",
        "1024-compact",
        1024,
        "batch"
    ),
    subsystem!(
        "vector_normalized",
        "vector_normalized_roundtrip",
        "64-wide-384",
        64,
        "operation"
    ),
];

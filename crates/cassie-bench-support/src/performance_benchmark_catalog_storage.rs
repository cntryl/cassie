//! Storage key framing, ALP column codecs, snapshot reads, and indexed SQL.

use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernels {
    ($owner:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal, $access:literal, $family:literal) => {
        scenario!(
            concat!("perf.storage.", $workload, ".", $scale),
            $family,
            $access,
            $owner,
            $workload,
            $scale,
            $rows,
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

pub const KERNELS: &[PerformanceBenchmarkScenario] = &[
    kernels!(
        "tier1_hotpath_keys",
        "storage_key_frame",
        "empty-prefix",
        0,
        "key",
        "key_encoding",
        "core_read"
    ),
    kernels!(
        "tier1_hotpath_keys",
        "storage_key_frame",
        "row-key",
        0,
        "key",
        "key_encoding",
        "core_read"
    ),
    kernels!(
        "tier1_hotpath_keys",
        "storage_key_frame",
        "binary-key",
        0,
        "key",
        "key_encoding",
        "core_read"
    ),
    kernels!(
        "tier1_hotpath_keys",
        "storage_key_frame",
        "wide-prefix",
        0,
        "key",
        "key_encoding",
        "core_read"
    ),
    kernels!(
        "tier1_hotpath_row_codec",
        "storage_alp_scale",
        "exact-hundredths",
        0,
        "operation",
        "column_codec",
        "column_analytics"
    ),
    kernels!(
        "tier1_hotpath_row_codec",
        "storage_alp_scale",
        "boundaries",
        0,
        "operation",
        "column_codec",
        "column_analytics"
    ),
    kernels!(
        "tier1_hotpath_row_codec",
        "storage_alp_chunk_encode",
        "nullable-144",
        0,
        "operation",
        "column_codec",
        "column_analytics"
    ),
    kernels!(
        "tier1_hotpath_row_codec",
        "storage_alp_chunk_encode",
        "fallback-129",
        0,
        "operation",
        "column_codec",
        "column_analytics"
    ),
    kernels!(
        "tier1_hotpath_row_codec",
        "storage_alp_chunk_decode",
        "nullable-144",
        0,
        "operation",
        "column_codec",
        "column_analytics"
    ),
    kernels!(
        "tier1_hotpath_row_codec",
        "storage_alp_chunk_selected",
        "nullable-144",
        0,
        "operation",
        "column_codec",
        "column_analytics"
    ),
];

macro_rules! subsystems {
    ($owner:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal, $access:literal, $family:literal) => {
        scenario!(
            concat!("perf.storage.", $workload, ".", $scale),
            $family,
            $access,
            $owner,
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

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[subsystems!(
    "tier2_subsystem_storage",
    "storage_snapshot_range",
    "1k-snapshot",
    1_024,
    "row",
    "snapshot_range",
    "core_read"
)];

macro_rules! embedded {
    ($owner:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal, $access:literal, $family:literal) => {
        scenario!(
            concat!("perf.storage.", $workload, ".", $scale),
            $family,
            $access,
            $owner,
            $workload,
            $scale,
            $rows,
            Tier3,
            Batch,
            Representative,
            $unit,
            Disabled,
            None,
            None
        )
    };
}

pub const EMBEDDED: &[PerformanceBenchmarkScenario] = &[
    embedded!(
        "tier3_system_query",
        "storage_alp_projection",
        "100k-indexed",
        100_000,
        "statement",
        "column_scan",
        "column_analytics"
    ),
    embedded!(
        "tier3_system_query",
        "storage_alp_index_build",
        "100k-index-build",
        100_000,
        "statement",
        "column_index_build",
        "write_path"
    ),
];

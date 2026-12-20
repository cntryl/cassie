//! Catalog kernels and subsystem workloads use the existing Cargo benchmark owners.
use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernel {
    ($access:literal, $workload:literal, $unit:literal) => {
        scenario!(
            concat!("perf.kernel.", $workload),
            "catalog",
            $access,
            "tier1_hotpath_catalog",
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
            concat!("perf.catalog.", $workload, ".", $scale),
            "catalog",
            $access,
            "tier2_subsystem_catalog",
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

macro_rules! embedded {
    ($access:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal) => {
        scenario!(
            concat!("perf.catalog.", $workload, ".", $scale),
            "catalog",
            $access,
            "tier3_system_generated_sources",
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

pub const KERNELS: &[PerformanceBenchmarkScenario] = &[
    kernel!("catalog_lookup", "catalog_builtin_array_element", "lookup"),
    kernel!("catalog_lookup", "catalog_builtin_array_oid", "lookup"),
    kernel!("catalog_lookup", "catalog_builtin_name_hit", "lookup"),
    kernel!("catalog_lookup", "catalog_builtin_name_miss", "lookup"),
    kernel!("catalog_lookup", "catalog_builtin_oid_hit", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_builtin_routine_overloads",
        "lookup"
    ),
    kernel!("catalog_lookup", "catalog_builtin_type_parse", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_field_declared_domain",
        "operation"
    ),
    kernel!("catalog_lookup", "catalog_field_type_miss", "lookup"),
    kernel!("catalog_lookup", "catalog_field_type_quoted_tail", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_normalize_search_path",
        "operation"
    ),
    kernel!("catalog_lookup", "catalog_not_null_memo_hit", "lookup"),
    kernel!("catalog_lookup", "catalog_operator_signature", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_quote_identifier_escaped",
        "operation"
    ),
    kernel!(
        "catalog_lookup",
        "catalog_quote_identifier_plain",
        "operation"
    ),
    kernel!("catalog_lookup", "catalog_relation_first_hit", "lookup"),
    kernel!("catalog_lookup", "catalog_relation_forbidden", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_relation_label_shadowed",
        "lookup"
    ),
    kernel!("catalog_lookup", "catalog_relation_label_visible", "lookup"),
    kernel!("catalog_lookup", "catalog_relation_late_hit", "lookup"),
    kernel!("catalog_lookup", "catalog_relation_miss", "lookup"),
    kernel!("catalog_lookup", "catalog_relation_qualified", "lookup"),
    kernel!("catalog_lookup", "catalog_revision_binding", "lookup"),
    kernel!("catalog_lookup", "catalog_revision_publication", "lookup"),
    kernel!("catalog_lookup", "catalog_routine_ambiguous", "lookup"),
    kernel!("catalog_lookup", "catalog_routine_signature_hit", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_routine_signature_label",
        "lookup"
    ),
    kernel!("catalog_lookup", "catalog_routine_signature_miss", "lookup"),
    kernel!("catalog_lookup", "catalog_schema_declared_id", "operation"),
    kernel!("catalog_lookup", "catalog_schema_field_first", "lookup"),
    kernel!("catalog_lookup", "catalog_schema_field_miss", "lookup"),
    kernel!("catalog_lookup", "catalog_schema_field_tail", "lookup"),
    kernel!("catalog_lookup", "catalog_scope_current", "lookup"),
    kernel!("catalog_lookup", "catalog_scope_empty", "lookup"),
    kernel!("catalog_lookup", "catalog_scope_explicit", "lookup"),
    kernel!("catalog_lookup", "catalog_scope_implicit", "lookup"),
    kernel!(
        "catalog_lookup",
        "catalog_signature_parse_nested",
        "operation"
    ),
    kernel!("catalog_lookup", "catalog_stored_name_ambiguous", "lookup"),
    kernel!("catalog_lookup", "catalog_stored_name_exact", "lookup"),
    kernel!("catalog_lookup", "catalog_stored_name_fallback", "lookup"),
];

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystem!(
        "catalog_identity",
        "catalog_relation_identity_batch",
        "32-implicit",
        32,
        "lookup"
    ),
    subsystem!(
        "catalog_identity",
        "catalog_relation_identity_batch",
        "512-long-path",
        512,
        "lookup"
    ),
    subsystem!(
        "catalog_identity",
        "catalog_relation_identity_batch",
        "512-explicit",
        512,
        "lookup"
    ),
    subsystem!(
        "catalog_identity",
        "catalog_relation_label_batch",
        "32-labels",
        32,
        "lookup"
    ),
    subsystem!(
        "catalog_identity",
        "catalog_relation_label_batch",
        "512-labels",
        512,
        "lookup"
    ),
    subsystem!(
        "catalog_routines",
        "catalog_routine_identity_batch",
        "16-routines-2-databases",
        16,
        "lookup"
    ),
    subsystem!(
        "catalog_routines",
        "catalog_routine_identity_batch",
        "128-routines-16-databases",
        128,
        "lookup"
    ),
    subsystem!(
        "catalog_routines",
        "catalog_function_scope_aliases",
        "16-aliases-2-databases",
        16,
        "batch"
    ),
    subsystem!(
        "catalog_routines",
        "catalog_function_scope_aliases",
        "128-aliases-16-databases",
        128,
        "batch"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_capture",
        "32-narrow",
        32,
        "request"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_capture",
        "256-wide",
        256,
        "request"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_capture",
        "32-budget",
        32,
        "request"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_capture",
        "32-canceled",
        32,
        "request"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_database_scope",
        "32-owner-scope",
        32,
        "batch"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_database_scope",
        "256-owner-scope",
        256,
        "batch"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_delta",
        "32-own-delta",
        32,
        "batch"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_delta",
        "256-own-delta",
        256,
        "batch"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_compare",
        "256-other-db",
        256,
        "comparison"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_compare",
        "256-owner-change",
        256,
        "comparison"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_rebase",
        "32-disjoint",
        32,
        "comparison"
    ),
    subsystem!(
        "catalog_snapshot",
        "catalog_snapshot_rebase",
        "32-duplicate-oid",
        32,
        "comparison"
    ),
    subsystem!(
        "catalog_schema",
        "catalog_schema_clone",
        "8-fields",
        8,
        "operation"
    ),
    subsystem!(
        "catalog_schema",
        "catalog_schema_clone",
        "128-fields",
        128,
        "operation"
    ),
    subsystem!(
        "catalog_discovery",
        "catalog_discovery_tables",
        "32-tables-2-databases",
        32,
        "batch"
    ),
    subsystem!(
        "catalog_discovery",
        "catalog_discovery_tables",
        "512-tables-16-databases",
        512,
        "batch"
    ),
    subsystem!(
        "catalog_discovery",
        "catalog_discovery_attributes",
        "256-owner-attributes",
        256,
        "result_row"
    ),
    subsystem!(
        "catalog_dependencies",
        "catalog_graph_dependency_batch",
        "32-graphs",
        32,
        "batch"
    ),
    subsystem!(
        "catalog_revision",
        "catalog_derived_metadata_batch",
        "16-warm",
        16,
        "batch"
    ),
    subsystem!(
        "catalog_revision",
        "catalog_derived_metadata_batch",
        "16-revision",
        16,
        "batch"
    ),
];

pub const EMBEDDED: &[PerformanceBenchmarkScenario] = &[
    embedded!(
        "generated_source",
        "catalog_relation_lookup",
        "100k",
        100_000,
        "query"
    ),
    embedded!(
        "generated_source",
        "catalog_routine_lookup",
        "100k",
        100_000,
        "query"
    ),
    embedded!(
        "generated_source",
        "catalog_relation_introspection",
        "100k",
        100_000,
        "query"
    ),
];

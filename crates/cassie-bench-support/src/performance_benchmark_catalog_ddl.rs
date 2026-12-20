//! DDL kernels and subsystem workloads use the existing Cargo benchmark owners.
use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernel {
    ($access:literal, $workload:literal, $unit:literal) => {
        scenario!(
            concat!("perf.kernel.", $workload),
            "ddl",
            $access,
            "tier1_hotpath_ddl",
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
            concat!("perf.ddl.", $workload, ".", $scale),
            "ddl",
            $access,
            "tier2_subsystem_ddl",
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
            concat!("perf.ddl.", $workload, ".", $scale),
            "core_read",
            $access,
            "tier3_system_query",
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
    kernel!("ddl", "ddl_apply_relation_replacements", "operation"),
    kernel!("ddl", "ddl_cast_targets_function", "operation"),
    kernel!("ddl", "ddl_cast_targets_operator", "operation"),
    kernel!("ddl", "ddl_cast_targets_protected_miss", "operation"),
    kernel!("ddl", "ddl_composite_field_ambiguous", "operation"),
    kernel!("ddl", "ddl_composite_field_rename", "operation"),
    kernel!("ddl", "ddl_constraint_attachment_invalid", "operation"),
    kernel!("ddl", "ddl_constraint_attachment_unique", "operation"),
    kernel!("ddl", "ddl_constraint_drop_explicit_hit", "operation"),
    kernel!("ddl", "ddl_constraint_drop_generated_hit", "operation"),
    kernel!("ddl", "ddl_constraint_drop_required_missing", "operation"),
    kernel!("ddl", "ddl_constraint_drop_same_suffix_miss", "operation"),
    kernel!("ddl", "ddl_constraint_drop_suffix_miss", "operation"),
    kernel!("ddl", "ddl_domain_constraint_rename", "operation"),
    kernel!("ddl", "ddl_enum_label_byte_boundary", "operation"),
    kernel!("ddl", "ddl_enum_label_too_long", "operation"),
    kernel!("ddl", "ddl_enum_literal_cast", "operation"),
    kernel!("ddl", "ddl_index_key_equality", "operation"),
    kernel!("ddl", "ddl_index_key_sort", "operation"),
    kernel!("ddl", "ddl_primary_key_named_first", "operation"),
    kernel!("ddl", "ddl_primary_key_named_last", "operation"),
    kernel!("ddl", "ddl_primary_key_singleton", "operation"),
    kernel!("ddl", "ddl_primary_key_unnamed_interleaved", "operation"),
    kernel!("ddl", "ddl_primary_key_unnamed_pair", "operation"),
    kernel!("ddl", "ddl_schema_name_explicit", "operation"),
    kernel!("ddl", "ddl_schema_name_fallback", "operation"),
    kernel!("ddl", "ddl_schema_name_unchanged", "operation"),
    kernel!("ddl", "ddl_schema_object_member", "operation"),
    kernel!("ddl", "ddl_schema_object_wrong_database", "operation"),
    kernel!("ddl", "ddl_schema_qualifier_fallback", "operation"),
    kernel!("ddl", "ddl_schema_qualifier_parsed", "operation"),
    kernel!("ddl", "ddl_schema_qualifier_protected_miss", "operation"),
    kernel!("ddl", "ddl_table_reference_hit", "operation"),
    kernel!("ddl", "ddl_table_reference_protected_miss", "operation"),
];

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_drop_lifecycle",
        "16-generated-drop",
        16,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_drop_lifecycle",
        "128-generated-drop",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_drop_lifecycle",
        "128-composite-drop",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_drop_lifecycle",
        "128-wrong-suffix",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_drop_lifecycle",
        "128-same-suffix",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_index_lifecycle",
        "16-index-attach",
        16,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_index_lifecycle",
        "128-index-attach-late-key",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_index_lifecycle",
        "128-index-in-use",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_constraints",
        "ddl_constraint_index_lifecycle",
        "128-index-partial",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_dependencies",
        "ddl_foreign_key_dependency",
        "16-fk-early",
        16,
        "lookup"
    ),
    subsystem!(
        "ddl_dependencies",
        "ddl_foreign_key_dependency",
        "128-fk-late",
        128,
        "lookup"
    ),
    subsystem!(
        "ddl_dependencies",
        "ddl_foreign_key_dependency",
        "128-fk-absent",
        128,
        "lookup"
    ),
    subsystem!(
        "ddl_dependencies",
        "ddl_foreign_key_cascade",
        "128-fk-cascade",
        128,
        "workflow"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_schema_rewrite_batch",
        "8-bound-schema-views",
        8,
        "batch"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_schema_rewrite_batch",
        "64-bound-schema-views",
        64,
        "batch"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_schema_rewrite_batch",
        "64-schema-fallback-views",
        64,
        "batch"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_composite_view_rewrite",
        "8-composite-views",
        8,
        "batch"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_composite_view_rewrite",
        "64-composite-views-with-ambiguity",
        64,
        "batch"
    ),
    subsystem!(
        "ddl_types",
        "ddl_domain_constraint_lifecycle",
        "8-domain-checks",
        8,
        "workflow"
    ),
    subsystem!(
        "ddl_types",
        "ddl_domain_constraint_lifecycle",
        "64-domain-checks",
        64,
        "workflow"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_domain_view_rewrite",
        "32-domain-cast-views",
        32,
        "batch"
    ),
    subsystem!(
        "ddl_types",
        "ddl_enum_label_validation",
        "16-enum-labels",
        16,
        "operation"
    ),
    subsystem!(
        "ddl_types",
        "ddl_enum_label_validation",
        "128-enum-labels",
        128,
        "operation"
    ),
    subsystem!(
        "ddl_types",
        "ddl_enum_label_validation",
        "128-enum-late-duplicate",
        128,
        "operation"
    ),
    subsystem!(
        "ddl_rewrite",
        "ddl_enum_view_rewrite",
        "32-enum-cast-views",
        32,
        "batch"
    ),
    subsystem!(
        "ddl_dependencies",
        "ddl_graph_guard_batch",
        "8-graphs-backed",
        8,
        "workflow"
    ),
    subsystem!(
        "ddl_dependencies",
        "ddl_graph_guard_batch",
        "32-graphs-unbacked",
        32,
        "workflow"
    ),
];

pub const EMBEDDED: &[PerformanceBenchmarkScenario] = &[
    embedded!(
        "ddl",
        "ddl_drop_missing_constraint",
        "100k-ddl",
        100_000,
        "statement"
    ),
    embedded!(
        "ddl",
        "ddl_drop_missing_constraint_same_suffix",
        "100k-ddl-same-suffix",
        100_000,
        "statement"
    ),
];

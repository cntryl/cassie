//! Planner kernels, composed plans and cold embedded queries.

use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernels {
    ($workload:literal, $scale:literal, $rows:literal, $unit:literal, $access:literal) => {
        scenario!(
            concat!("perf.planner.", $workload, ".", $scale),
            "core_read",
            $access,
            "tier1_hotpath_planner",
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
    kernels!("planner_cte_liveness", "empty", 0, "plan", "planner"),
    kernels!("planner_cte_liveness", "mixed-16", 0, "plan", "planner"),
    kernels!(
        "planner_cte_liveness",
        "transitive-48",
        0,
        "plan",
        "planner"
    ),
    kernels!("planner_cte_liveness", "scope-shadow", 0, "plan", "planner"),
    kernels!(
        "planner_cte_liveness",
        "budget-refusal",
        0,
        "plan",
        "planner"
    ),
    kernels!("planner_bound", "constant", 0, "predicate", "planner"),
    kernels!(
        "planner_bound",
        "shape-admission",
        0,
        "predicate",
        "planner"
    ),
    kernels!("planner_scalar_shape", "seek", 0, "plan", "planner"),
    kernels!("planner_scalar_shape", "prefix", 0, "plan", "planner"),
    kernels!(
        "planner_scalar_shape",
        "composite-range",
        0,
        "plan",
        "planner"
    ),
    kernels!(
        "planner_scalar_shape",
        "nullable-topk",
        0,
        "plan",
        "planner"
    ),
    kernels!(
        "planner_scalar_shape",
        "nullable-refusal",
        0,
        "plan",
        "planner"
    ),
    kernels!(
        "planner_scalar_shape",
        "expression-equality",
        0,
        "plan",
        "planner"
    ),
    kernels!(
        "planner_partial_predicate",
        "matched-conjunct",
        0,
        "predicate",
        "planner"
    ),
    kernels!(
        "planner_partial_predicate",
        "disjunction",
        0,
        "predicate",
        "planner"
    ),
    kernels!(
        "planner_adaptive_choice",
        "guard-pass",
        0,
        "plan",
        "planner"
    ),
    kernels!(
        "planner_adaptive_choice",
        "confidence-refusal",
        0,
        "plan",
        "planner"
    ),
];

macro_rules! subsystems {
    ($workload:literal, $scale:literal, $rows:literal, $unit:literal, $access:literal) => {
        scenario!(
            concat!("perf.planner.", $workload, ".", $scale),
            "core_read",
            $access,
            "tier2_subsystem_planner",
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

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystems!(
        "planner_join_enumeration",
        "3-selective",
        3,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_join_enumeration",
        "6-connected",
        6,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_join_enumeration",
        "6-deferred-on",
        6,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_join_enumeration",
        "8-exhaustive",
        8,
        "plan",
        "planner"
    ),
    subsystems!("planner_join_enumeration", "9-greedy", 9, "plan", "planner"),
    subsystems!(
        "planner_join_enumeration",
        "3-ineligible",
        3,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_logical_plan",
        "set-and-order",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_logical_plan",
        "wide-projection",
        128,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_logical_plan",
        "named-command",
        1,
        "plan",
        "planner"
    ),
    subsystems!("planner_physical_plan", "scalar-skew", 1, "plan", "planner"),
    subsystems!(
        "planner_physical_plan",
        "statistics-sparse",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_physical_plan",
        "aggregate-eligible",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_physical_plan",
        "aggregate-reject",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_physical_plan",
        "column-batch",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_physical_plan",
        "time-series-range",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_physical_plan",
        "time-series-refusal",
        1,
        "plan",
        "planner"
    ),
    subsystems!(
        "planner_physical_plan",
        "retrieval-flags",
        1,
        "plan",
        "planner"
    ),
];

macro_rules! embedded {
    ($workload:literal, $scale:literal, $rows:literal, $unit:literal, $access:literal) => {
        scenario!(
            concat!("perf.planner.", $workload, ".", $scale),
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

pub const EMBEDDED: &[PerformanceBenchmarkScenario] = &[
    embedded!(
        "planner_cold_explain",
        "100k-5-relations",
        100_000,
        "plan",
        "join"
    ),
    embedded!(
        "planner_cold_join_query",
        "100k-5-relations",
        100_000,
        "query",
        "join"
    ),
];

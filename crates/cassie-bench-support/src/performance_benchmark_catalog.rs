use super::super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! scenario {
    (
        $id:expr, $family:literal, $access:literal,
        $owner:literal, $workload:literal, $scale:expr, $rows:expr,
        $tier:ident, $timing:ident, $class:ident, $unit:literal,
        $cache:ident, $clients:expr, $workers:expr $(,)?
    ) => {
        PerformanceBenchmarkScenario {
            scenario_id: $id,
            family: $family,
            access_family: $access,
            benchmark: $owner,
            workload: $workload,
            fixture_scale: $scale,
            fixture_rows: $rows,
            declared_tier: BenchmarkTier::$tier,
            timing_mode: BenchmarkTimingMode::$timing,
            operation_unit: $unit,
            evidence_role: EvidenceRole::Gate,
            fixture_class: FixtureClass::$class,
            result_cache_policy: ResultCachePolicy::$cache,
            client_count: $clients,
            worker_count: $workers,
            memory_evidence: "recorded_peak_query_memory_bytes",
            fallback_evidence: "recorded_fallback_reason",
            explain_evidence: $access,
            metrics_evidence: "recorded_runtime_metrics",
        }
    };
}

#[path = "performance_benchmark_catalog_binder.rs"]
mod binder_cases;
#[path = "performance_benchmark_catalog_catalog.rs"]
mod catalog_cases;
#[path = "performance_benchmark_catalog_core.rs"]
mod core_cases;
#[path = "performance_benchmark_catalog_ddl.rs"]
mod ddl_cases;
#[path = "performance_benchmark_catalog_embeddings.rs"]
mod embedding_cases;
#[path = "performance_benchmark_catalog_executor.rs"]
mod executor_cases;
#[path = "performance_benchmark_catalog_expressions.rs"]
mod expression_cases;
#[path = "performance_benchmark_catalog_maintenance.rs"]
mod maintenance_cases;
#[path = "performance_benchmark_catalog_mutations.rs"]
mod mutations_cases;
#[path = "performance_benchmark_catalog_planner.rs"]
mod planner_cases;
#[path = "performance_benchmark_catalog_runtime.rs"]
mod runtime_cases;
#[path = "performance_benchmark_catalog_search.rs"]
mod search_cases;
#[path = "performance_benchmark_catalog_sql.rs"]
mod sql_cases;
#[path = "performance_benchmark_catalog_storage.rs"]
mod storage_cases;
#[path = "performance_benchmark_catalog_tier1.rs"]
mod tier1;
#[path = "performance_benchmark_catalog_tier2.rs"]
mod tier2;
#[path = "performance_benchmark_catalog_tier2_application.rs"]
mod tier2_application;
#[path = "performance_benchmark_catalog_tier2_mechanisms.rs"]
mod tier2_mechanisms;
#[path = "performance_benchmark_catalog_tier3.rs"]
mod tier3;
#[path = "performance_benchmark_catalog_tier4.rs"]
mod tier4;
#[path = "performance_benchmark_catalog_tier5.rs"]
mod tier5;
#[path = "performance_benchmark_catalog_tier6.rs"]
mod tier6;
#[path = "performance_benchmark_catalog_vector.rs"]
mod vector_cases;

pub fn scenarios() -> impl Iterator<Item = &'static PerformanceBenchmarkScenario> {
    tier1::SCENARIOS
        .iter()
        .chain(core_cases::KERNELS)
        .chain(runtime_cases::KERNELS)
        .chain(sql_cases::KERNELS)
        .chain(vector_cases::KERNELS)
        .chain(catalog_cases::KERNELS)
        .chain(ddl_cases::KERNELS)
        .chain(embedding_cases::KERNELS)
        .chain(expression_cases::KERNELS)
        .chain(planner_cases::KERNELS)
        .chain(search_cases::KERNELS)
        .chain(binder_cases::KERNELS)
        .chain(maintenance_cases::KERNELS)
        .chain(mutations_cases::KERNELS)
        .chain(storage_cases::KERNELS)
        .chain(executor_cases::KERNELS)
        .chain(tier2::SCENARIOS)
        .chain(core_cases::BATCHES)
        .chain(runtime_cases::SUBSYSTEMS)
        .chain(sql_cases::SUBSYSTEMS)
        .chain(vector_cases::SUBSYSTEMS)
        .chain(catalog_cases::SUBSYSTEMS)
        .chain(ddl_cases::SUBSYSTEMS)
        .chain(embedding_cases::SUBSYSTEMS)
        .chain(expression_cases::SUBSYSTEMS)
        .chain(planner_cases::SUBSYSTEMS)
        .chain(search_cases::SUBSYSTEMS)
        .chain(binder_cases::SUBSYSTEMS)
        .chain(maintenance_cases::SUBSYSTEMS)
        .chain(mutations_cases::SUBSYSTEMS)
        .chain(storage_cases::SUBSYSTEMS)
        .chain(executor_cases::SUBSYSTEMS)
        .chain(tier2_application::SCENARIOS)
        .chain(tier2_mechanisms::SCENARIOS)
        .chain(tier3::SCENARIOS)
        .chain(catalog_cases::EMBEDDED)
        .chain(ddl_cases::EMBEDDED)
        .chain(embedding_cases::EMBEDDED)
        .chain(expression_cases::EMBEDDED)
        .chain(planner_cases::EMBEDDED)
        .chain(search_cases::EMBEDDED)
        .chain(binder_cases::EMBEDDED)
        .chain(maintenance_cases::EMBEDDED)
        .chain(mutations_cases::EMBEDDED)
        .chain(storage_cases::EMBEDDED)
        .chain(executor_cases::EMBEDDED)
        .chain(tier4::SCENARIOS)
        .chain(tier5::SCENARIOS)
        .chain(tier5::LEGACY_SCENARIOS)
        .chain(tier6::SCENARIOS)
}

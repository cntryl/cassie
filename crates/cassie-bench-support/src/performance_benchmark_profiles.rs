use super::{performance_graph_topology, DeploymentProfile, PerformanceBenchmarkScenario};

const GRAPH_TOPOLOGY_DEPLOYMENT_PROFILE_ID: &str = "local-dev-graph-topology-memory-64m";
const COLUMN_STARTUP_DEPLOYMENT_PROFILE_ID: &str = "local-dev-column-startup-disk";

const STANDARD_METRICS_CAPTURED: &[&str] = &[
    "p50_us",
    "p95_us",
    "p99_us",
    "throughput_ops_per_sec",
    "fallback_counters",
    "cache_occupancy",
    "storage_family_operations",
    "feature_family_metrics",
];

const LOCAL_PROFILE_NON_GOALS: &[&str] = &[
    "not_sla",
    "not_ci_gate",
    "not_production_ready_promotion",
    "not_disk_sync_unless_bench_midge_disk",
];

const APPLE_M5_PROFILE_NON_GOALS: &[&str] = &[
    "not_native_linux",
    "not_global_production_ready_promotion",
    "not_support_policy_evidence",
];

const NATIVE_LINUX_PROFILE_NON_GOALS: &[&str] = &[
    "not_sla_until_complete_evidence_is_retained",
    "not_cross_architecture_evidence",
    "not_support_policy_evidence_until_owner_approval",
];

pub const DEPLOYMENT_PROFILES: &[DeploymentProfile] = &[
    DeploymentProfile {
        profile_id: COLUMN_STARTUP_DEPLOYMENT_PROFILE_ID,
        host_shape: "local developer workstation; record actual host and filesystem in artifacts",
        storage_mode: "midge_disk_local",
        data_shape: "fixed-width heap rows with 100 rows per column segment",
        workload_mix: "reopen and validate an existing column index",
        fixture_scale: "1k+100k",
        benchmark_command: "STRESS_FILTER=startup_column_validation cargo bench --locked --bench tier5_scaling_lifecycle",
        cache_evidence: "fresh engine on each reopen",
        metrics_captured: &[
            "p50_us",
            "p95_us",
            "column_batches.startup_validation",
        ],
        known_non_goals: LOCAL_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: GRAPH_TOPOLOGY_DEPLOYMENT_PROFILE_ID,
        host_shape: "local developer workstation; record actual host in artifacts",
        storage_mode: "in_memory_midge_fallback",
        data_shape: "rooted trees: nine exact degree/depth/fanout points; 64 MiB query memory",
        workload_mix: "tier5_scaling_graph topology-axis queries",
        fixture_scale: "graph-topology-axes",
        benchmark_command: "cargo bench --locked --bench tier5_scaling_graph",
        cache_evidence: "execution result cache disabled; plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: LOCAL_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "workstation-apple-m5-arm64-apfs",
        host_shape: "Apple M5 workstation, arm64, APFS",
        storage_mode: "midge_disk_apfs",
        data_shape: "deterministic generated read-model fixture",
        workload_mix: "Tier 1 through Tier 6 registered workloads",
        fixture_scale: "10k+100k+250k",
        benchmark_command:
            "CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=workstation-apple-m5-arm64-apfs cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: APPLE_M5_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "native-linux-amd64-disk",
        host_shape: "GitHub-hosted Linux amd64 runner with recorded host and filesystem metadata",
        storage_mode: "midge_disk_native_linux",
        data_shape: "deterministic generated read-model fixture",
        workload_mix: "Tier 1 through Tier 6 registered workloads",
        fixture_scale: "10k+100k+250k",
        benchmark_command:
            "CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=native-linux-amd64-disk cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: NATIVE_LINUX_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "native-linux-arm64-disk",
        host_shape: "GitHub-hosted Linux arm64 runner with recorded host and filesystem metadata",
        storage_mode: "midge_disk_native_linux",
        data_shape: "deterministic generated read-model fixture",
        workload_mix: "Tier 1 through Tier 6 registered workloads",
        fixture_scale: "10k+100k+250k",
        benchmark_command:
            "CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=native-linux-arm64-disk cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: NATIVE_LINUX_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "local-dev-fallback-2k",
        host_shape: "local developer workstation",
        storage_mode: "in_memory_midge_fallback",
        data_shape: "deterministic generated subsystem fixture",
        workload_mix: "single benchmark owner workload",
        fixture_scale: "2k",
        benchmark_command: "cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: LOCAL_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "local-dev-fallback-10k",
        host_shape: "local developer workstation",
        storage_mode: "in_memory_midge_fallback",
        data_shape: "deterministic generated read-model fixture",
        workload_mix: "single benchmark owner workload",
        fixture_scale: "10k",
        benchmark_command: "cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: LOCAL_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "local-dev-fallback-100k",
        host_shape: "local developer workstation",
        storage_mode: "in_memory_midge_fallback",
        data_shape: "deterministic generated read-model fixture",
        workload_mix: "single benchmark owner workload",
        fixture_scale: "100k",
        benchmark_command: "cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: LOCAL_PROFILE_NON_GOALS,
        default_manual: true,
    },
    DeploymentProfile {
        profile_id: "local-dev-fallback-250k",
        host_shape: "local developer workstation",
        storage_mode: "in_memory_midge_fallback",
        data_shape: "deterministic generated read-model fixture",
        workload_mix: "single benchmark owner workload",
        fixture_scale: "250k",
        benchmark_command: "cargo bench --locked --bench <owner-benchmark>",
        cache_evidence: "plan_cache.entries",
        metrics_captured: STANDARD_METRICS_CAPTURED,
        known_non_goals: LOCAL_PROFILE_NON_GOALS,
        default_manual: true,
    },
];

pub fn deployment_profile_for_id(profile_id: &str) -> Option<&'static DeploymentProfile> {
    DEPLOYMENT_PROFILES
        .iter()
        .find(|profile| profile.profile_id == profile_id)
}

pub(crate) fn required_deployment_profile_id(owner: &str) -> Option<&'static str> {
    (owner == performance_graph_topology::OWNER).then_some(GRAPH_TOPOLOGY_DEPLOYMENT_PROFILE_ID)
}

pub fn deployment_profile_for_scenario(
    benchmark: &PerformanceBenchmarkScenario,
) -> Option<&'static DeploymentProfile> {
    if benchmark.benchmark == "tier5_scaling_lifecycle"
        && benchmark.workload == "startup_column_validation"
        && matches!(
            (benchmark.fixture_scale, benchmark.fixture_rows),
            ("1k", 1_000) | ("100k", 100_000)
        )
        && super::validate_scenario_contract(benchmark).is_ok()
    {
        return deployment_profile_for_id(COLUMN_STARTUP_DEPLOYMENT_PROFILE_ID);
    }
    if super::validate_scenario_contract(benchmark).is_ok()
        && performance_graph_topology::is_graph_topology_fixture(
            benchmark.benchmark,
            benchmark.workload,
            benchmark.fixture_scale,
            benchmark.fixture_rows,
            benchmark.fixture_class == super::FixtureClass::Scaling,
        )
    {
        return deployment_profile_for_id(GRAPH_TOPOLOGY_DEPLOYMENT_PROFILE_ID);
    }
    DEPLOYMENT_PROFILES
        .iter()
        .find(|profile| profile.fixture_scale == benchmark.fixture_scale)
}

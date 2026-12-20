use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub use crate::performance_benchmarks::BenchmarkTier;
use crate::performance_benchmarks::{
    benchmark_scenarios, expected_complete_benchmark_manifest, required_deployment_profile_id,
    validate_scenario_contract, PerformanceBenchmarkScenario,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunCategory {
    Timed,
    Product,
    Diagnostic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub package: String,
    pub target: String,
    pub tier: BenchmarkTier,
    pub category: RunCategory,
    pub required_features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_deployment_profile_id: Option<String>,
}

impl Target {
    #[must_use]
    pub fn new(
        package: &str,
        target: &str,
        tier: BenchmarkTier,
        category: RunCategory,
        features: &[&str],
    ) -> Self {
        Self {
            package: package.to_owned(),
            target: target.to_owned(),
            tier,
            category,
            required_deployment_profile_id: required_deployment_profile_id(target)
                .map(str::to_owned),
            required_features: features
                .iter()
                .map(|feature| (*feature).to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoPackage>,
}

#[derive(Debug, Deserialize)]
struct CargoPackage {
    name: String,
    targets: Vec<CargoTarget>,
}

#[derive(Debug, Deserialize)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
    #[serde(default, rename = "required-features")]
    required_features: Vec<String>,
}

#[must_use]
/// Returns the registered Cargo targets represented by the scenario catalog and support tools.
///
/// # Panics
///
/// Panics when scenarios for one target disagree about its tier or run category.
pub fn registered_targets() -> Vec<Target> {
    let mut records = BTreeMap::<String, Target>::new();
    for scenario in benchmark_scenarios() {
        let name = scenario.benchmark;
        let tier = BenchmarkTier::from_number(scenario.declared_tier.number())
            .expect("scenario tier must be 1 through 6");
        let target = Target::new(
            package_for_target(name),
            name,
            tier,
            RunCategory::Timed,
            &[],
        );
        if let Some(previous) = records.insert(name.to_owned(), target.clone()) {
            assert_eq!(
                previous, target,
                "target registry metadata conflicts for {name}"
            );
        }
    }
    for (target, tier, category) in [
        (
            "tier3_application_queries",
            BenchmarkTier::Tier3,
            RunCategory::Diagnostic,
        ),
        (
            "tier4_projection_sustained",
            BenchmarkTier::Tier4,
            RunCategory::Diagnostic,
        ),
        (
            "tier4_projection_write",
            BenchmarkTier::Tier4,
            RunCategory::Diagnostic,
        ),
        (
            "tier4_pgwire_fixture_profile",
            BenchmarkTier::Tier4,
            RunCategory::Diagnostic,
        ),
        (
            "tier5_time_series_mixed",
            BenchmarkTier::Tier5,
            RunCategory::Diagnostic,
        ),
        (
            "tier5_embedding_workloads",
            BenchmarkTier::Tier5,
            RunCategory::Product,
        ),
        (
            "tier3_product_graph",
            BenchmarkTier::Tier3,
            RunCategory::Product,
        ),
        (
            "tier3_product_column",
            BenchmarkTier::Tier3,
            RunCategory::Product,
        ),
        (
            "tier5_product_projection",
            BenchmarkTier::Tier5,
            RunCategory::Product,
        ),
        (
            "tier5_product_fulltext",
            BenchmarkTier::Tier5,
            RunCategory::Product,
        ),
        (
            "tier5_product_time_series",
            BenchmarkTier::Tier5,
            RunCategory::Product,
        ),
        (
            "relevance_cranfield",
            BenchmarkTier::Tier3,
            RunCategory::Diagnostic,
        ),
    ] {
        records.insert(
            target.to_owned(),
            Target::new("cassie-e2e", target, tier, category, &[]),
        );
    }
    let replay = Target::new(
        "cassie-e2e",
        "tier3_replay_durability",
        BenchmarkTier::Tier3,
        RunCategory::Diagnostic,
        &["replay-benchmark-observation"],
    );
    records.insert(replay.target.clone(), replay);

    records.into_values().collect()
}

fn package_for_target(target: &str) -> &'static str {
    match target {
        "tier1_hotpath_request_controls" | "tier2_subsystem_core" => "cassie-core",
        "tier1_hotpath_sql" | "tier2_subsystem_parser" => "cassie-sql",
        "tier1_hotpath_binder" | "tier2_subsystem_binder_crate" => "cassie-binder",
        "tier1_hotpath_catalog" | "tier2_subsystem_catalog" => "cassie-catalog",
        "tier1_hotpath_runtime" | "tier2_subsystem_runtime" => "cassie-runtime",
        "tier1_hotpath_executor" | "tier2_subsystem_executor_crate" => "cassie-executor",
        "tier1_hotpath_expressions" | "tier2_subsystem_expressions" => "cassie-expressions",
        "tier1_hotpath_mutations" | "tier2_subsystem_mutations" => "cassie-mutations",
        "tier1_hotpath_ddl" | "tier2_subsystem_ddl" => "cassie-ddl",
        "tier1_hotpath_maintenance" | "tier2_subsystem_maintenance" => "cassie-maintenance",
        "tier1_hotpath_planner" | "tier2_subsystem_planner" => "cassie-planner",
        "tier1_hotpath_local_embedding" | "tier2_subsystem_local_embeddings" => "cassie-embeddings",
        "tier1_hotpath_search_vector" | "tier1_hotpath_bm25" | "tier2_subsystem_search" => {
            "cassie-search"
        }
        "tier1_hotpath_vector_distance" | "tier2_subsystem_vector" => "cassie-vector",
        "tier1_hotpath_row_codec" | "tier1_hotpath_keys" | "tier2_subsystem_storage" => {
            "cassie-storage"
        }
        "tier1_hotpath_filter_projection"
        | "tier1_hotpath_predicates"
        | "tier1_hotpath_topk"
        | "tier1_hotpath_graph_paths"
        | "tier2_subsystem_binder"
        | "tier2_subsystem_column_scan"
        | "tier2_subsystem_executor"
        | "tier2_subsystem_generated_sources"
        | "tier2_subsystem_graph"
        | "tier2_subsystem_hybrid"
        | "tier2_subsystem_ingest"
        | "tier2_subsystem_plan_cache"
        | "tier2_subsystem_sql_planning"
        | "tier2_subsystem_statement_pipeline"
        | "tier2_subsystem_operator_shapes" => "cassie-engine",
        "tier1_hotpath_pgwire" | "tier2_subsystem_protocol_handlers" => "cassie",
        _ => "cassie-e2e",
    }
}

/// Checks Cargo target placement and the timed owner manifest used by the suite validator.
///
/// # Errors
///
/// Returns an error for missing, duplicate, incorrectly placed, or mismatched targets.
pub fn validate_cargo_metadata(targets: &[Target], metadata_json: &str) -> Result<(), String> {
    let metadata: CargoMetadata =
        serde_json::from_str(metadata_json).map_err(|error| error.to_string())?;
    let packages = metadata
        .packages
        .iter()
        .map(|package| (package.name.as_str(), package))
        .collect::<BTreeMap<_, _>>();
    let mut registered = BTreeSet::new();
    for target in targets {
        let key = (target.package.as_str(), target.target.as_str());
        if !registered.insert(key) {
            return Err(format!(
                "duplicate registry target {}/{}",
                target.package, target.target
            ));
        }
        let package = packages.get(target.package.as_str()).ok_or_else(|| {
            format!(
                "registry package {} is missing from Cargo metadata",
                target.package
            )
        })?;
        let matches = package
            .targets
            .iter()
            .filter(|candidate| {
                candidate.name == target.target && candidate.kind.iter().any(|kind| kind == "bench")
            })
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(format!(
                "Cargo bench target {}/{} must be registered exactly once (found {})",
                target.package,
                target.target,
                matches.len()
            ));
        }
        let mut expected = target.required_features.clone();
        let mut actual = matches[0].required_features.clone();
        expected.sort();
        actual.sort();
        if expected != actual {
            return Err(format!(
                "required features mismatch for {}/{}: registry {:?}, Cargo {:?}",
                target.package, target.target, expected, actual
            ));
        }
    }
    for package in &metadata.packages {
        for candidate in &package.targets {
            if candidate.kind.iter().any(|kind| kind == "bench")
                && !registered.contains(&(package.name.as_str(), candidate.name.as_str()))
            {
                return Err(format!(
                    "Cargo bench target {}/{} is missing from the registry",
                    package.name, candidate.name
                ));
            }
        }
    }
    let scenarios = benchmark_scenarios().copied().collect::<Vec<_>>();
    validate_scenario_registry(targets, &scenarios)?;
    validate_timed_owner_manifest(targets)
}

fn validate_timed_owner_manifest(targets: &[Target]) -> Result<(), String> {
    let manifest = expected_complete_benchmark_manifest()?;
    let expected = manifest
        .iter()
        .map(|(owner, inventory)| (owner.as_str(), inventory.tier))
        .collect::<BTreeSet<_>>();
    let mut timed = BTreeSet::new();
    for target in targets
        .iter()
        .filter(|target| target.category == RunCategory::Timed)
    {
        let owner = target.target.as_str();
        if !timed.insert((owner, target.tier.number())) {
            return Err(format!("duplicate timed registry owner {owner}"));
        }
        let required_profile = required_deployment_profile_id(owner);
        if target.required_deployment_profile_id.as_deref() != required_profile {
            return Err(format!(
                "registry owner {owner} requires deployment profile {required_profile:?}"
            ));
        }
    }
    if timed != expected {
        let missing = expected.difference(&timed).collect::<Vec<_>>();
        let unexpected = timed.difference(&expected).collect::<Vec<_>>();
        return Err(format!(
            "timed registry owners differ from the complete suite: missing {missing:?}, unexpected {unexpected:?}"
        ));
    }
    Ok(())
}

/// Verifies unique scenario IDs and exact target-to-tier ownership.
///
/// # Errors
///
/// Returns an error for duplicate IDs, invalid scenario contracts, missing targets, or tier mismatch.
pub fn validate_scenario_registry(
    targets: &[Target],
    scenarios: &[PerformanceBenchmarkScenario],
) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for scenario in scenarios {
        if !ids.insert(scenario.scenario_id) {
            return Err(format!("duplicate scenario id {}", scenario.scenario_id));
        }
        validate_scenario_contract(scenario)?;
        let target = targets
            .iter()
            .find(|target| target.target == scenario.benchmark)
            .ok_or_else(|| {
                format!(
                    "scenario {} target {} is missing from the target registry",
                    scenario.scenario_id, scenario.benchmark
                )
            })?;
        if target.tier.number() != scenario.declared_tier.number() {
            return Err(format!(
                "wrong-tier target registration for {}: target Tier {}, scenario Tier {}",
                scenario.benchmark,
                target.tier.number(),
                scenario.declared_tier.number()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;

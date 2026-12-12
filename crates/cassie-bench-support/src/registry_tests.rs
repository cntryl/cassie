use std::collections::BTreeMap;
use std::process::Command;

use serde_json::json;

use super::{
    registered_targets, validate_cargo_metadata, validate_scenario_registry,
    validate_timed_owner_manifest, BenchmarkTier, RunCategory, Target,
};
use crate::performance_benchmarks::{
    benchmark_for_benchmark, benchmark_scenarios, expected_complete_benchmark_manifest,
    validate_complete_benchmark_artifacts,
};

#[test]
fn should_reject_wrong_tier_target_ownership() {
    // Arrange
    let scenarios = benchmark_scenarios().copied().collect::<Vec<_>>();
    let scenario = scenarios[0];
    let wrong_tier = if scenario.declared_tier.number() == 1 {
        BenchmarkTier::Tier2
    } else {
        BenchmarkTier::Tier1
    };
    let targets = [Target::new(
        "cassie-e2e",
        scenario.benchmark,
        wrong_tier,
        RunCategory::Timed,
        &[],
    )];

    // Act
    let result = validate_scenario_registry(&targets, &[scenario]);

    // Assert
    assert!(result.unwrap_err().contains("wrong-tier"));
}

#[test]
fn should_reject_duplicate_scenario_ids() {
    // Arrange
    let scenario = *benchmark_scenarios()
        .next()
        .expect("scenario catalog is non-empty");
    let targets = [Target::new(
        "cassie-e2e",
        scenario.benchmark,
        BenchmarkTier::from_number(scenario.declared_tier.number())
            .expect("declared tier is valid"),
        RunCategory::Timed,
        &[],
    )];

    // Act
    let result = validate_scenario_registry(&targets, &[scenario, scenario]);

    // Assert
    assert!(result.unwrap_err().contains("duplicate scenario id"));
}

#[test]
fn should_reject_target_registration_with_missing_cargo_target() {
    // Arrange
    let targets = [Target::new(
        "cassie-core",
        "missing",
        BenchmarkTier::Tier1,
        RunCategory::Timed,
        &[],
    )];
    let metadata = r#"{"packages":[{"name":"cassie-core","targets":[]}]}"#;

    // Act
    let result = validate_cargo_metadata(&targets, metadata);

    // Assert
    assert!(result.unwrap_err().contains("missing"));
}

#[test]
fn should_reject_cargo_feature_placement_mismatch() {
    // Arrange
    let targets = [Target::new(
        "cassie-core",
        "tier1_memory",
        BenchmarkTier::Tier1,
        RunCategory::Timed,
        &["bench-feature"],
    )];
    let metadata = r#"{"packages":[{"name":"cassie-core","targets":[{"name":"tier1_memory","kind":["bench"],"required-features":[]}]}]}"#;

    // Act
    let result = validate_cargo_metadata(&targets, metadata);

    // Assert
    assert!(result.unwrap_err().contains("required features mismatch"));
}

#[test]
fn should_match_workspace_cargo_benchmark_targets() {
    // Arrange
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run Cargo metadata for the benchmark workspace");
    assert!(output.status.success(), "Cargo metadata failed");
    let metadata = String::from_utf8(output.stdout).expect("Cargo metadata is UTF-8");

    // Act
    let result = validate_cargo_metadata(&registered_targets(), &metadata);

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn should_register_application_queries_as_a_tier_three_diagnostic() {
    // Arrange
    let owner = "tier3_application_queries";
    let manifest = expected_complete_benchmark_manifest().expect("complete owner manifest");

    // Act
    let targets = registered_targets()
        .into_iter()
        .filter(|target| target.target == owner)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(targets.len(), 1);
    let target = &targets[0];
    assert_eq!(target.package, "cassie-e2e");
    assert_eq!(target.tier, BenchmarkTier::Tier3);
    assert_eq!(target.category, RunCategory::Diagnostic);
    assert_eq!(target.required_features, Vec::<String>::new());
    assert!(target.required_deployment_profile_id.is_none());
    assert!(!manifest.contains_key(owner));
}

#[test]
fn should_register_each_server_protocol_case() {
    // Arrange
    let cases = [
        ("pgwire_codec", "message"),
        ("prepared_statement_loop", "message"),
        ("json_serialization", "row"),
        ("bind_parameter_decode", "parameter"),
    ];

    // Act
    let registered = cases.map(|(workload, _)| {
        benchmark_for_benchmark("tier2_subsystem_protocol_handlers", workload, "512")
            .map(|scenario| scenario.operation_unit)
    });

    // Assert
    assert_eq!(registered, cases.map(|(_, unit)| Some(unit)));
}

#[test]
fn should_match_the_timed_registry_to_the_complete_suite_manifest() {
    // Arrange
    let targets = registered_targets();
    let manifest = expected_complete_benchmark_manifest().expect("complete owner manifest");

    // Act
    let registered_timed = targets
        .iter()
        .filter(|target| target.category == RunCategory::Timed)
        .map(|target| (target.target.as_str(), target.tier.number()))
        .collect::<BTreeMap<_, _>>();
    let required = manifest
        .iter()
        .map(|(owner, inventory)| (owner.as_str(), inventory.tier))
        .collect::<BTreeMap<_, _>>();

    // Assert
    assert_eq!(registered_timed, required);
    let separate = targets
        .iter()
        .find(|target| target.target == "tier5_time_series_mixed")
        .expect("retain the direct mixed campaign in the Cargo inventory");
    assert_eq!(separate.category, RunCategory::Diagnostic);
    assert_eq!(separate.tier, BenchmarkTier::Tier5);
}

#[test]
fn should_reject_timed_owner_manifest_drift() {
    // Arrange
    let mut targets = registered_targets();
    let owner = "tier5_scaling_graph";
    let mixed = "tier5_time_series_mixed";
    for target in &mut targets {
        if target.target == owner {
            target.category = RunCategory::Diagnostic;
        } else if target.target == mixed {
            target.category = RunCategory::Timed;
        }
    }

    // Act
    let result = validate_timed_owner_manifest(&targets);

    // Assert
    let error = result.expect_err("timed owner preflight must detect both changes");
    assert!(
        error.contains(&format!("missing [({owner:?}, 5)]")),
        "{error}"
    );
    assert!(
        error.contains(&format!("unexpected [({mixed:?}, 5)]")),
        "{error}"
    );
}

#[test]
fn should_publish_the_required_graph_profile_in_the_registry() {
    // Arrange
    let targets = registered_targets();
    let graph = targets
        .iter()
        .find(|target| target.target == "tier5_scaling_graph")
        .unwrap();
    let weighted = targets
        .iter()
        .find(|target| target.target == "tier3_system_graph")
        .unwrap();

    // Act
    let graph_record = serde_json::to_value(graph).unwrap();
    let weighted_record = serde_json::to_value(weighted).unwrap();

    // Assert
    assert_eq!(
        graph_record["required_deployment_profile_id"],
        "local-dev-graph-topology-memory-64m"
    );
    assert!(weighted_record
        .get("required_deployment_profile_id")
        .is_none());
}

#[test]
fn should_refuse_an_explicitly_mislabeled_graph_suite_artifact() {
    // Arrange
    let owner = "tier5_scaling_graph";
    let mut manifest = expected_complete_benchmark_manifest().expect("complete owner manifest");
    manifest.retain(|target, _| target == owner);
    let mut artifact = json!({
        "schema_version": "cntryl-stress.v2",
        "suite": owner,
        "run_profile": "default",
        "environment": {"git_commit": "campaign-head", "rustc_version": "campaign-toolchain"},
        "metadata": {"run_id": "campaign-id", "filtered_run": false, "owner_suite_complete": true},
        "summaries": [],
    });

    // Act
    let mut validate = |profile| {
        if let Some(profile) = profile {
            artifact["metadata"]["deployment_profile_id"] = json!(profile);
        }
        validate_complete_benchmark_artifacts(
            &manifest,
            &BTreeMap::from([(owner.to_owned(), artifact.to_string())]),
        )
        .expect_err("incomplete graph artifact cannot satisfy the suite")
    };
    let implicit_profile = validate(None);
    let correct_profile = validate(Some("local-dev-graph-topology-memory-64m"));
    let incorrect_profile = validate(Some("native-linux-arm64-disk"));

    // Assert
    assert!(
        implicit_profile.contains("missing scenarios"),
        "{implicit_profile}"
    );
    assert_eq!(correct_profile, implicit_profile);
    assert!(
        incorrect_profile.contains("deployment profile"),
        "{incorrect_profile}"
    );
}

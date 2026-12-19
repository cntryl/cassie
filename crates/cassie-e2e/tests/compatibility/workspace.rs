//! Keep lower-level workspace packages independent of database orchestration.

use std::collections::{HashMap, HashSet};
use std::process::Command;

use serde::Deserialize;

#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    // Cargo reports the package name here even when a dependency is renamed.
    name: String,
    // Normal dependencies have a null kind. A dev-dependency cannot serve a library.
    kind: Option<String>,
}

fn workspace_packages() -> HashMap<String, Package> {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["metadata", "--locked", "--no-deps", "--format-version=1"])
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let workspace: Workspace = serde_json::from_slice(&output.stdout).expect("workspace packages");
    workspace
        .packages
        .into_iter()
        .map(|package| (package.name.clone(), package))
        .collect()
}

#[test]
fn should_depend_directly_on_subsystem_owners() {
    // Arrange
    let packages = workspace_packages();

    for consumer in ["cassie-engine", "cassie", "cassie-e2e"] {
        // Act
        let direct: HashSet<_> = packages[consumer]
            .dependencies
            .iter()
            .filter(|dep| dep.kind.is_none())
            .map(|dep| dep.name.as_str())
            .collect();

        // Assert
        for owner in ["cassie-catalog", "cassie-runtime", "cassie-storage"] {
            assert!(direct.contains(owner), "{consumer} must depend on {owner}");
        }
    }
}

#[test]
fn should_declare_direct_dependencies_for_sql_semantics() {
    // Arrange
    let packages = workspace_packages();
    let required = [
        ("cassie-binder", "cassie-sql"),
        ("cassie-ddl", "cassie-core"),
        ("cassie-ddl", "cassie-sql"),
        ("cassie-engine", "cassie-ddl"),
        ("cassie-engine", "cassie-executor"),
        ("cassie-engine", "cassie-maintenance"),
        ("cassie-engine", "cassie-mutations"),
        ("cassie-executor", "cassie-core"),
        ("cassie-maintenance", "cassie-sql"),
        ("cassie-mutations", "cassie-core"),
        ("cassie-mutations", "cassie-sql"),
        ("cassie-expressions", "cassie-core"),
        ("cassie-expressions", "cassie-sql"),
        ("cassie-planner", "cassie-core"),
        ("cassie-planner", "cassie-sql"),
        ("cassie-e2e", "cassie-planner"),
    ];

    for (consumer, owner) in required {
        // Act
        let direct = packages[consumer]
            .dependencies
            .iter()
            .any(|dep| dep.kind.is_none() && dep.name == owner);

        // Assert
        assert!(direct, "{consumer} must depend directly on {owner}");
    }
}

const SUBSYSTEMS: [&str; 8] = [
    "cassie-binder",
    "cassie-catalog",
    "cassie-ddl",
    "cassie-executor",
    "cassie-expressions",
    "cassie-maintenance",
    "cassie-mutations",
    "cassie-planner",
];

/// The subsystems each subsystem may depend on directly. The read pipeline is
/// layered; mutations, DDL and maintenance receive rows from the engine instead
/// of depending on the executor.
const ALLOWED_SUBSYSTEM_EDGES: [(&str, &[&str]); 8] = [
    ("cassie-catalog", &[]),
    ("cassie-expressions", &["cassie-catalog"]),
    ("cassie-binder", &["cassie-catalog", "cassie-expressions"]),
    (
        "cassie-planner",
        &["cassie-binder", "cassie-catalog", "cassie-expressions"],
    ),
    (
        "cassie-executor",
        &["cassie-catalog", "cassie-expressions", "cassie-planner"],
    ),
    (
        "cassie-mutations",
        &["cassie-catalog", "cassie-expressions"],
    ),
    ("cassie-ddl", &["cassie-binder", "cassie-catalog"]),
    (
        "cassie-maintenance",
        &["cassie-catalog", "cassie-expressions"],
    ),
];

fn transitive_dependencies<'a>(
    packages: &'a HashMap<String, Package>,
    root: &'a str,
) -> HashSet<&'a str> {
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(name) = pending.pop() {
        if seen.insert(name) {
            pending.extend(
                packages[name]
                    .dependencies
                    .iter()
                    .filter(|dep| dep.kind.is_none())
                    .map(|dep| dep.name.as_str())
                    .filter(|dep| packages.contains_key(*dep)),
            );
        }
    }
    seen.remove(root);
    seen
}

#[test]
fn should_keep_subsystems_independent_of_engine() {
    // Arrange
    let packages = workspace_packages();

    for subsystem in SUBSYSTEMS
        .into_iter()
        .chain(["cassie-runtime", "cassie-storage"])
    {
        // Act
        let reached = transitive_dependencies(&packages, subsystem);

        // Assert
        for forbidden in ["cassie-engine", "cassie", "cassie-e2e"] {
            assert!(
                !reached.contains(forbidden),
                "{subsystem} depends on {forbidden}"
            );
        }
    }
}

#[test]
fn should_depend_only_on_allowed_subsystems() {
    // Arrange
    let packages = workspace_packages();

    for (subsystem, allowed) in ALLOWED_SUBSYSTEM_EDGES {
        // Act
        let direct: Vec<_> = packages[subsystem]
            .dependencies
            .iter()
            .filter(|dep| dep.kind.is_none())
            .map(|dep| dep.name.as_str())
            .filter(|dep| SUBSYSTEMS.contains(dep))
            .collect();

        // Assert
        for dependency in direct {
            assert!(
                allowed.contains(&dependency),
                "{subsystem} may not depend on {dependency}"
            );
        }
    }
}

#[test]
fn should_reach_storage_only_from_the_executor() {
    // Arrange
    let packages = workspace_packages();

    for subsystem in SUBSYSTEMS
        .into_iter()
        .filter(|name| *name != "cassie-executor")
        .chain(["cassie-runtime"])
    {
        // Act
        let reached = transitive_dependencies(&packages, subsystem);

        // Assert
        assert!(
            !reached.contains("cassie-storage"),
            "{subsystem} depends on cassie-storage"
        );
    }
}

#[test]
fn should_keep_storage_below_every_subsystem() {
    // Arrange
    let packages = workspace_packages();

    // Act
    let reached = transitive_dependencies(&packages, "cassie-storage");

    // Assert
    for subsystem in SUBSYSTEMS {
        assert!(
            !reached.contains(subsystem),
            "cassie-storage depends on {subsystem}"
        );
    }
}

#[test]
fn should_keep_runtime_independent_of_sql_and_specialist_crates() {
    // Arrange
    let packages = workspace_packages();

    // Act
    let reached = transitive_dependencies(&packages, "cassie-runtime");

    // Assert
    for forbidden in [
        "cassie-sql",
        "cassie-vector",
        "cassie-search",
        "cassie-embeddings",
    ] {
        assert!(
            !reached.contains(forbidden),
            "cassie-runtime depends on {forbidden}"
        );
    }
}

#[test]
fn should_keep_runtime_a_shared_layer_that_depends_only_on_core() {
    // Arrange
    let packages = workspace_packages();

    // Act
    let runtime_dependencies = packages["cassie-runtime"]
        .dependencies
        .iter()
        .filter(|dep| dep.kind.is_none())
        .map(|dep| dep.name.as_str())
        .filter(|dep| packages.contains_key(*dep))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        runtime_dependencies,
        ["cassie-core"],
        "subsystems share cassie-runtime, so it may depend only on cassie-core"
    );
}

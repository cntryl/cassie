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
}

#[test]
fn should_keep_subsystems_independent_of_engine() {
    // Arrange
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
    let packages: HashMap<_, _> = workspace
        .packages
        .iter()
        .map(|package| (package.name.as_str(), package))
        .collect();

    let subsystems = [
        "cassie-binder",
        "cassie-catalog",
        "cassie-ddl",
        "cassie-executor",
        "cassie-expressions",
        "cassie-maintenance",
        "cassie-mutations",
        "cassie-planner",
        "cassie-runtime",
    ];

    // Act
    for subsystem in subsystems {
        let mut pending = vec![subsystem];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if seen.insert(name) {
                pending.extend(
                    packages[name]
                        .dependencies
                        .iter()
                        .map(|dep| dep.name.as_str())
                        .filter(|dep| packages.contains_key(dep)),
                );
            }
        }

        // Assert
        for forbidden in ["cassie-engine", "cassie", "cassie-e2e"]
            .into_iter()
            .chain(subsystems)
            .chain((subsystem == "cassie-catalog").then_some("cassie-storage"))
        {
            if forbidden == subsystem
                || (subsystem, forbidden) == ("cassie-binder", "cassie-catalog")
            {
                continue;
            }
            assert!(
                !seen.contains(forbidden),
                "{subsystem} depends on {forbidden}"
            );
        }
    }
}

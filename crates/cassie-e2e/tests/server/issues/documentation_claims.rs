//! Facts that the documentation states about the storage engine.

const README: &str = include_str!("../../../../../README.md");
const MANIFEST: &str = include_str!("../../../../../Cargo.toml");
const RECOVERY: &str = include_str!("../../../../../docs/storage-recovery-qualification.md");

/// The version of the `cntryl-midge` dependency of the workspace.
fn midge_version() -> &'static str {
    MANIFEST
        .lines()
        .find(|line| line.starts_with("cntryl-midge = "))
        .and_then(|line| line.split('"').nth(1))
        .expect("the workspace names a Midge version")
}

/// Refs #2066.
#[test]
fn should_name_the_midge_version_of_the_workspace_or_none_in_the_readme() {
    // Arrange
    let expected = format!("`cntryl-midge` {}", midge_version());

    // Act
    let stale = README
        .match_indices("`cntryl-midge` ")
        .map(|(start, _)| &README[start..])
        .filter(|claim| {
            claim
                .trim_start_matches("`cntryl-midge` ")
                .starts_with(|next: char| next.is_ascii_digit())
        })
        .filter(|claim| !claim.starts_with(&expected))
        .map(|claim| claim.lines().next().unwrap_or_default())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(stale, Vec::<&str>::new());
}

/// Refs #2066.
#[test]
fn should_name_the_two_commit_policies_that_cassie_uses() {
    // Arrange
    let record = RECOVERY
        .lines()
        .find(|line| line.starts_with("| REC-08 "))
        .expect("REC-08");

    // Act
    let named = ["Buffered", "CloudAsync", "CloudStrict"]
        .map(|policy| record.to_lowercase().contains(&policy.to_lowercase()));

    // Assert
    assert_eq!(named, [true, true, false], "{record}");
    assert!(record.contains("crash"), "what a crash can lose: {record}");
}

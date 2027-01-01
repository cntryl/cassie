//! Schema changes that only change definitions commit beside row writes of
//! tables that they do not use.

use crate::support_sql_script::{on, sql, Database};

/// The sqlstate of `COMMIT` for `change` when another session runs `write`
/// before it, or `None` when it commits.
fn refusal(change: &str, write: &str) -> Option<String> {
    let mut database = Database::with(&[
        "CREATE TABLE used (a INT)",
        "INSERT INTO used VALUES (1)",
        "CREATE TABLE written (a INT)",
        "CREATE VIEW old_view AS SELECT a FROM used",
        "CREATE MATERIALIZED VIEW old_rows AS SELECT a FROM used",
        "CREATE SEQUENCE old_numbers",
    ]);
    let script = [
        on("writer", "SELECT 1").succeeds(),
        sql("BEGIN").succeeds(),
        sql(change).succeeds(),
        on("writer", write).succeeds(),
        sql("COMMIT").completes("COMMIT"),
        on("writer", "SELECT count(*) FROM written").succeeds(),
    ];
    let differences = database.differences(&script);
    (!differences.is_empty()).then_some(differences)
}

/// Refs #2783.
#[test]
fn should_commit_new_definitions_beside_rows_written_to_another_table() {
    // Arrange
    let changes = [
        "CREATE VIEW fresh AS SELECT a FROM used",
        "CREATE VIEW fresh AS SELECT a FROM written",
        "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM used",
        "CREATE SEQUENCE fresh",
        "DROP VIEW old_view",
        "DROP MATERIALIZED VIEW old_rows",
        "ALTER MATERIALIZED VIEW old_rows RENAME TO new_rows",
    ];

    // Act
    let refused = changes
        .iter()
        .filter_map(|change| {
            let refusal = refusal(change, "INSERT INTO written VALUES (1)")?;
            Some(format!("{change}: {refusal}"))
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// Refs #2783.
#[test]
fn should_refuse_a_new_materialized_view_whose_source_was_written_since() {
    // Arrange
    let change = "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM written";

    // Act
    let refusal = refusal(change, "INSERT INTO written VALUES (1)");

    // Assert
    assert!(refusal.is_some_and(|refusal| refusal.contains("40001")));
}

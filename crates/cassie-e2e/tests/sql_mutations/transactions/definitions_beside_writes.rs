//! Schema changes that only change definitions commit beside row writes of
//! tables that they do not use.

use crate::support_sql::new_in_memory_cassie;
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
        "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM written",
        "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM old_view",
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
fn should_mark_a_new_materialized_view_stale_when_its_source_was_written_since() {
    // Arrange
    let creations: [&[&str]; 3] = [
        &["CREATE MATERIALIZED VIEW fresh AS SELECT a FROM source"],
        &[
            "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM source WITH NO DATA",
            "REFRESH MATERIALIZED VIEW fresh",
        ],
        &[
            "DROP MATERIALIZED VIEW fresh",
            "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM source",
        ],
    ];
    let writes = [
        "SELECT 1",
        "INSERT INTO written VALUES (1)",
        "INSERT INTO source VALUES (3)",
        "UPDATE source SET a = 7",
        "DELETE FROM source",
        "TRUNCATE source",
    ];

    // Act
    let states = creations.map(|creation| {
        writes.map(|write| {
            let cassie = new_in_memory_cassie().expect("create Cassie");
            cassie.startup().expect("start Cassie");
            let [creator, other] =
                ["creator", "other"].map(|user| cassie.create_session(user, None));
            let run = |session, sql: &str| {
                cassie
                    .execute_sql(session, sql, vec![])
                    .unwrap_or_else(|error| panic!("{write}: {sql}: {error}"));
            };
            run(&creator, "CREATE TABLE source (a INT)");
            run(&creator, "CREATE TABLE written (a INT)");
            run(&creator, "INSERT INTO source VALUES (1)");
            if creation[0].starts_with("DROP") {
                run(&creator, "CREATE TABLE replaced (a INT)");
                run(
                    &creator,
                    "CREATE MATERIALIZED VIEW fresh AS SELECT a FROM replaced",
                );
            }
            run(&creator, "BEGIN");
            for statement in creation {
                run(&creator, statement);
            }
            run(&other, write);
            run(&creator, "COMMIT");
            let view = cassie
                .catalog
                .get_materialized_projection("postgres.public.fresh")
                .expect("the record of the view");
            (view.freshness.as_str().to_owned(), view.lag)
        })
    });

    // Assert
    let state = |freshness: &str, lag| (freshness.to_owned(), lag);
    for states in states {
        assert_eq!(
            states,
            [
                state("fresh", 0),
                state("fresh", 0),
                state("stale", 1),
                state("stale", 1),
                state("stale", 1),
                state("stale", 1),
            ]
        );
    }
}

/// Refs #2783.
#[test]
fn should_keep_the_freshness_of_a_renamed_materialized_view() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| {
        cassie
            .execute_sql(&session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    };
    for name in ["old", "current"] {
        run(&format!("CREATE TABLE {name}_source (a INT)"));
        run(&format!(
            "CREATE MATERIALIZED VIEW {name} AS SELECT a FROM {name}_source"
        ));
    }
    run("INSERT INTO old_source VALUES (1)");
    run("ALTER TABLE current_source ADD COLUMN b INT DEFAULT 4");

    // Act
    for name in ["old", "current"] {
        run(&format!(
            "ALTER MATERIALIZED VIEW {name} RENAME TO {name}_twice"
        ));
        run(&format!(
            "ALTER MATERIALIZED VIEW {name}_twice RENAME TO {name}_renamed"
        ));
    }

    // Assert
    let states = ["old", "current"].map(|name| {
        let view = cassie
            .catalog
            .get_materialized_projection(&format!("postgres.public.{name}_renamed"))
            .expect("the record of the view");
        (view.freshness.as_str().to_owned(), view.lag)
    });
    assert_eq!(states, [("stale".to_owned(), 1), ("fresh".to_owned(), 0)]);
}

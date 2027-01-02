//! A delete counts and returns every row that it matched, also one that its own
//! cascade removed first, and never a row that only the cascade removed.

use cassie::types::Value;
use cassie_test_support::support_sql_fixture::{sql_fixture, SqlFixture};

/// `a` is the parent of `b`, which is the parent of `c`, and the other way
/// round. The rows are deleted in the order of their ids.
const CHAINS: [&str; 2] = [
    "('a', NULL), ('b', 'a'), ('c', 'b')",
    "('a', 'b'), ('b', 'c'), ('c', NULL)",
];

fn fixture(rows: &str, action: &str) -> SqlFixture {
    sql_fixture(
        "fk-cascaded-matches",
        &[
            "CREATE TABLE t (id TEXT PRIMARY KEY, parent TEXT)",
            &format!("INSERT INTO t VALUES {rows}"),
            &format!(
                "ALTER TABLE t ADD CONSTRAINT t_parent FOREIGN KEY (parent) REFERENCES t (id) \
                 ON DELETE {action}"
            ),
            "CREATE TABLE u (id TEXT)",
            "INSERT INTO u VALUES ('a'), ('b')",
        ],
    )
}

/// The command tag of `sql` and the rows that it returns, in order.
fn outcome(fixture: &SqlFixture, sql: &str) -> (String, Vec<String>) {
    let result = fixture.execute(sql).expect(sql);
    let mut rows = result
        .rows()
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| match value {
                    Value::String(text) => text.as_str(),
                    Value::Null => "-",
                    other => panic!("unexpected value {other:?}"),
                })
                .collect()
        })
        .collect::<Vec<String>>();
    rows.sort_unstable();
    (result.command().to_owned(), rows)
}

fn expected(command: &str, rows: &[&str]) -> (String, Vec<String>) {
    let rows = rows.iter().map(|row| (*row).to_owned()).collect();
    (command.to_owned(), rows)
}

fn rows_left(fixture: &SqlFixture) -> Vec<String> {
    outcome(fixture, "SELECT id FROM t").1
}

/// Refs #2879.
#[test]
fn should_count_only_the_matched_row_of_a_circle_of_cascades() {
    for rows in [
        "('a', 'b'), ('b', 'a')",
        "('a', 'b'), ('b', 'c'), ('c', 'a')",
    ] {
        // Arrange
        let fixture = fixture(rows, "CASCADE");

        // Act
        let deleted = outcome(&fixture, "DELETE FROM t WHERE id = 'a' RETURNING id");

        // Assert
        assert_eq!(deleted, expected("DELETE 1", &["a"]), "{rows}");
        assert!(rows_left(&fixture).is_empty(), "{rows}");
    }
}

/// Refs #2879.
#[test]
fn should_count_matched_rows_that_a_cascade_of_the_delete_removed_first() {
    for rows in CHAINS {
        // Arrange
        let returning = fixture(rows, "CASCADE");
        let counting = fixture(rows, "CASCADE");

        // Act
        let returned = outcome(&returning, "DELETE FROM t RETURNING id");
        let counted = outcome(&counting, "DELETE FROM t");

        // Assert
        assert_eq!(returned, expected("DELETE 3", &["a", "b", "c"]), "{rows}");
        assert_eq!(counted, expected("DELETE 3", &[]), "{rows}");
        assert!(rows_left(&returning).is_empty(), "{rows}");
    }
}

/// Refs #2879.
#[test]
fn should_count_cascaded_matches_when_a_delete_joins_another_table() {
    for rows in CHAINS {
        for (sql, command) in [
            (
                "DELETE FROM t USING u WHERE t.id = u.id RETURNING t.id",
                "DELETE 2",
            ),
            (
                "MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE RETURNING t.id",
                "MERGE 2",
            ),
        ] {
            // Arrange
            let fixture = fixture(rows, "CASCADE");

            // Act
            let deleted = outcome(&fixture, sql);

            // Assert
            assert_eq!(deleted, expected(command, &["a", "b"]), "{sql} of {rows}");
        }
    }
}

/// Refs #2879.
#[test]
fn should_return_deleted_rows_as_they_were_before_their_parents_were_deleted() {
    for sql in [
        "DELETE FROM t RETURNING id, parent",
        "DELETE FROM t USING u WHERE t.id = u.id RETURNING t.id, t.parent",
    ] {
        for action in ["CASCADE", "SET NULL"] {
            // Arrange
            let fixture = fixture("('a', NULL), ('b', 'a')", action);

            // Act
            let deleted = outcome(&fixture, sql);

            // Assert
            assert_eq!(
                deleted,
                expected("DELETE 2", &["a-", "ba"]),
                "{action}: {sql}"
            );
        }
    }
}

/// Refs #2879.
#[test]
fn should_count_cascaded_matches_of_each_statement_in_a_transaction() {
    // Arrange
    let fixture = fixture(
        "('a', NULL), ('b', 'a'), ('c', NULL), ('d', 'c')",
        "CASCADE",
    );
    fixture.execute("BEGIN").expect("begin");

    // Act
    let first = outcome(&fixture, "DELETE FROM t WHERE id = 'a' RETURNING id");
    let second = outcome(&fixture, "DELETE FROM t RETURNING id");
    let third = outcome(&fixture, "DELETE FROM t RETURNING id");
    fixture.execute("ROLLBACK").expect("rollback");

    // Assert
    assert_eq!(first, expected("DELETE 1", &["a"]));
    assert_eq!(second, expected("DELETE 2", &["c", "d"]));
    assert_eq!(third, expected("DELETE 0", &[]));
    assert_eq!(rows_left(&fixture), ["a", "b", "c", "d"]);
}

/// Refs #2879.
#[test]
fn should_not_count_a_row_that_another_part_of_the_statement_deleted() {
    // Arrange
    let fixture = fixture("('a', NULL), ('b', NULL), ('c', 'b')", "CASCADE");

    // Act
    let deleted = outcome(
        &fixture,
        "WITH gone AS (DELETE FROM t WHERE id = 'a' RETURNING id) DELETE FROM t RETURNING id",
    );

    // Assert
    assert_eq!(deleted, expected("DELETE 2", &["b", "c"]));
    assert_eq!(rows_left(&fixture), [] as [String; 0]);
}

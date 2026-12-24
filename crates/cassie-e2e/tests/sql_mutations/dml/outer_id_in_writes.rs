//! A write reads the outer `id` in its subqueries, not the hidden row identity
//! of the inner table. Expected rows come from PostgreSQL 18.6 unless a test
//! says otherwise.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const SETUP: [&str; 8] = [
    "CREATE TABLE parent (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE child (parent_id INT, w INT)",
    "CREATE TABLE other (id INT, z INT)",
    "CREATE TABLE keys (k INT)",
    "INSERT INTO parent VALUES (1, 10), (2, 20), (3, 30)",
    "INSERT INTO child VALUES (1, 100), (2, 200)",
    "INSERT INTO other VALUES (1, 1), (2, 2), (4, 4)",
    "INSERT INTO keys VALUES (1), (2), (3)",
];

const PARENTS: &str = "SELECT id, v FROM parent ORDER BY id";
const UNCHANGED: &str = "1|10 2|20 3|30";

fn fixture() -> SqlFixture {
    sql_fixture("outer-id-in-writes", &SETUP)
}

/// The rows as text, or the error's state.
pub(super) fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => format!("{other:?}"),
    };
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.descriptor().sql_state.to_string(),
    }
}

/// What `statement` returns and what `after` reads once it has run.
fn run(statement: &str, after: &str) -> (String, String) {
    let fixture = fixture();
    let returned = answer(&fixture, statement);
    (returned, answer(&fixture, after))
}

type Outcome<'a> = (&'a str, (String, String));

fn outcomes<'a>(cases: &[(&'a str, &str, &str)]) -> Vec<Outcome<'a>> {
    cases
        .iter()
        .map(|(statement, _, _)| (*statement, run(statement, PARENTS)))
        .collect()
}

fn expected<'a>(cases: &[(&'a str, &str, &str)]) -> Vec<Outcome<'a>> {
    cases
        .iter()
        .map(|(statement, returned, left)| {
            (*statement, ((*returned).to_owned(), (*left).to_owned()))
        })
        .collect()
}

#[test]
fn should_delete_only_the_rows_without_a_child() {
    // Arrange
    let cases = [
        ("DELETE FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id)", "", "1|10 2|20"),
        ("DELETE FROM parent AS p WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id)", "", "1|10 2|20"),
        ("DELETE FROM parent WHERE id NOT IN (SELECT parent_id FROM child WHERE parent_id = id)", "", "1|10 2|20"),
        ("DELETE FROM parent WHERE v = 10 RETURNING (SELECT w FROM child WHERE parent_id = id)", "100", "2|20 3|30"),
        ("WITH gone AS (DELETE FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id) RETURNING v) SELECT v FROM gone", "30", "1|10 2|20"),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_write_the_value_of_the_matching_child() {
    // Arrange
    let cases = [
        ("UPDATE parent SET v = (SELECT w FROM child WHERE parent_id = id) WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id)", "", "1|100 2|200 3|30"),
        ("UPDATE parent AS p SET v = (SELECT w FROM child WHERE parent_id = id)", "", "1|100 2|200 3|-"),
        ("UPDATE parent SET v = 11 WHERE v = 10 RETURNING (SELECT w FROM child WHERE parent_id = id)", "100", "1|11 2|20 3|30"),
        ("UPDATE parent SET v = s.n FROM (SELECT 5 AS n) s WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id)", "", "1|5 2|5 3|30"),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_target_id_in_the_subqueries_of_a_merge() {
    // Arrange
    let cases = [
        ("MERGE INTO parent AS t USING keys AS s ON t.id = s.k WHEN MATCHED AND NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id) THEN DELETE", "", "1|10 2|20"),
        ("MERGE INTO parent AS t USING keys AS s ON t.id = s.k WHEN MATCHED THEN UPDATE SET v = (SELECT count(*) FROM child WHERE parent_id = id)", "", "1|1 2|1 3|0"),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_return_the_child_count_for_an_inserted_row() {
    // Arrange
    let statement = "INSERT INTO parent VALUES (4, 40) RETURNING (SELECT count(*) FROM child WHERE parent_id < id)";

    // Act
    let (returned, _) = run(statement, PARENTS);

    // Assert
    assert_eq!(returned, "2");
}

#[test]
fn should_copy_only_the_rows_without_a_child() {
    // Arrange
    let cases = [
        (
            "CREATE TABLE lonely AS SELECT v FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id)",
            "SELECT v FROM lonely",
            "30",
        ),
        (
            "INSERT INTO keys SELECT v FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id)",
            "SELECT k FROM keys WHERE k > 3",
            "30",
        ),
    ];

    // Act
    let actual = cases.map(|(statement, after, _)| (statement, run(statement, after).1));

    // Assert
    assert_eq!(
        actual,
        cases.map(|(statement, _, rows)| (statement, rows.to_owned()))
    );
}

#[test]
fn should_refuse_an_id_that_the_target_shares_with_another_relation() {
    // Arrange
    let cases = [
        ("DELETE FROM parent USING other WHERE parent.id = other.id AND EXISTS (SELECT 1 FROM child WHERE parent_id = id)", "42702", UNCHANGED),
        // `excluded.id` is ambiguous with the target's column.
        ("INSERT INTO parent VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = (SELECT count(*) FROM child WHERE parent_id = id)", "42702", UNCHANGED),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_keep_the_hidden_identity_in_a_write_without_a_declared_id() {
    // Arrange
    // PostgreSQL has no such name; Cassie reads the row identity.
    let statement = "DELETE FROM child WHERE id IN (SELECT id FROM child WHERE w = 100)";

    // Act
    let (_, left) = run(statement, "SELECT w FROM child");

    // Assert
    assert_eq!(left, "200");
}

#[test]
fn should_read_the_hidden_identity_of_the_target_in_a_joined_write() {
    // Arrange
    // PostgreSQL has no such name; Cassie reads the row identity, as a SELECT does.
    let cases = [
        ("DELETE FROM child WHERE child.id IN (SELECT c.id FROM child c WHERE w = 100)", "200"),
        ("DELETE FROM child WHERE id IS NOT NULL AND w IN (SELECT 100)", "200"),
        ("DELETE FROM child WHERE w = 100 AND EXISTS (SELECT 1 FROM keys WHERE k = 1 AND child.id IS NOT NULL)", "200"),
        ("DELETE FROM child USING keys WHERE child.id IS NOT NULL AND id IS NOT NULL AND k = 1 AND w = 100", "200"),
        ("UPDATE child SET w = 1 WHERE id IN (SELECT id FROM child WHERE w = 100)", "1 200"),
        ("UPDATE child SET w = length(id) WHERE parent_id IN (SELECT 1)", "36 200"),
    ];

    // Act
    let actual = cases.map(|(statement, _)| {
        (
            statement,
            run(statement, "SELECT w FROM child ORDER BY w").1,
        )
    });

    // Assert
    assert_eq!(
        actual,
        cases.map(|(statement, left)| (statement, left.to_owned()))
    );
}

#[test]
fn should_return_the_hidden_identity_of_a_row_a_joined_write_changed() {
    // Arrange
    let statement = "UPDATE child SET w = 1 WHERE parent_id IN (SELECT 1) RETURNING length(id)";

    // Act
    let (returned, _) = run(statement, "SELECT w FROM child");

    // Assert
    assert_eq!(returned, "36");
}

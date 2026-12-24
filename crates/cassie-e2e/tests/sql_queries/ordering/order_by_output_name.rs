//! `ORDER BY` with an output name reads the column behind that name, also where
//! `LIMIT` lets the first rows be picked during the scan. Expected rows come
//! from PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 6] = [
    "CREATE TABLE note (id INT PRIMARY KEY, w INT, h INT)",
    "INSERT INTO note VALUES (1, 10, 4), (2, 40, 3), (3, 30, 2), (4, 20, 1)",
    "CREATE TABLE keyed (id INT PRIMARY KEY, w INT)",
    "CREATE INDEX keyed_w ON keyed (w)",
    "INSERT INTO keyed VALUES (1, 10), (2, 40), (3, 20)",
    "CREATE TABLE loose (k INT, w INT)",
];

const LOOSE: &str = "INSERT INTO loose VALUES (1, 10), (2, 40), (3, 20)";

type Case = (&'static str, &'static [&'static [i64]]);

fn fixture() -> SqlFixture {
    let fixture = sql_fixture("order-by-output-name", &SETUP);
    fixture.execute(LOOSE).expect("rows without a key");
    fixture
}

fn integers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

fn expected(cases: &[Case]) -> Vec<(&'static str, Vec<Vec<Value>>)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, integers(rows)))
        .collect()
}

fn answers(cases: &[Case]) -> Vec<(&'static str, Vec<Vec<Value>>)> {
    let fixture = fixture();
    cases
        .iter()
        .map(|(sql, _)| (*sql, fixture.rows(sql)))
        .collect()
}

#[test]
fn should_pick_the_first_rows_by_a_renamed_column() {
    // Arrange
    let cases: [Case; 9] = [
        ("SELECT w AS x FROM note ORDER BY x DESC LIMIT 1", &[&[40]]),
        (
            "SELECT w AS x FROM note ORDER BY x LIMIT 2",
            &[&[10], &[20]],
        ),
        (
            "SELECT id, w AS x FROM note ORDER BY x DESC LIMIT 2",
            &[&[2, 40], &[3, 30]],
        ),
        (
            "SELECT w AS x FROM note ORDER BY x DESC LIMIT 2 OFFSET 1",
            &[&[30], &[20]],
        ),
        ("SELECT w AS x FROM note ORDER BY 1 DESC LIMIT 1", &[&[40]]),
        (
            "SELECT n.w AS x FROM note n ORDER BY x DESC LIMIT 1",
            &[&[40]],
        ),
        ("SELECT h AS w FROM note ORDER BY w LIMIT 1", &[&[1]]),
        (
            "SELECT w AS \"X y\" FROM note ORDER BY \"X y\" DESC LIMIT 1",
            &[&[40]],
        ),
        ("SELECT w AS x FROM keyed ORDER BY x DESC LIMIT 1", &[&[40]]),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_pick_the_first_rows_by_a_renamed_key_or_a_column_called_id() {
    // Arrange
    let cases: [Case; 6] = [
        ("SELECT id AS x FROM note ORDER BY x DESC LIMIT 1", &[&[4]]),
        (
            "SELECT id AS x, w FROM note ORDER BY x DESC LIMIT 1",
            &[&[4, 20]],
        ),
        (
            "SELECT w AS id FROM note ORDER BY id DESC LIMIT 1",
            &[&[40]],
        ),
        (
            "SELECT id AS x, w AS id FROM note ORDER BY id DESC LIMIT 1",
            &[&[2, 40]],
        ),
        (
            "SELECT w AS id FROM loose ORDER BY id DESC LIMIT 1",
            &[&[40]],
        ),
        ("SELECT w AS x FROM loose ORDER BY x DESC LIMIT 1", &[&[40]]),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_sort_by_an_output_called_id_over_a_table_without_that_column() {
    // Arrange
    let cases: [Case; 8] = [
        (
            "SELECT w AS id FROM loose ORDER BY id",
            &[&[10], &[20], &[40]],
        ),
        (
            "SELECT -w AS id FROM loose ORDER BY id LIMIT 2",
            &[&[-40], &[-20]],
        ),
        (
            "SELECT DISTINCT w AS id FROM loose ORDER BY id DESC",
            &[&[40], &[20], &[10]],
        ),
        (
            "SELECT DISTINCT ON (id) w / 40 AS id, k FROM loose ORDER BY id, k DESC",
            &[&[0, 3], &[1, 2]],
        ),
        (
            "SELECT k, row_number() OVER (ORDER BY w) AS id FROM loose ORDER BY id DESC LIMIT 1",
            &[&[2, 3]],
        ),
        (
            "SELECT w AS id FROM loose UNION SELECT k FROM loose ORDER BY id LIMIT 4",
            &[&[1], &[2], &[3], &[10]],
        ),
        (
            "SELECT a.w AS id, b.k FROM loose a JOIN loose b ON a.k = b.k ORDER BY id DESC LIMIT 1",
            &[&[40, 2]],
        ),
        (
            "SELECT w AS id FROM (SELECT * FROM loose) l ORDER BY id DESC LIMIT 1",
            &[&[40]],
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_sort_a_nested_query_by_a_renamed_column_before_its_limit() {
    // Arrange
    let cases: [Case; 4] = [
        (
            "SELECT (SELECT w AS x FROM note ORDER BY x DESC LIMIT 1)",
            &[&[40]],
        ),
        (
            "SELECT id FROM note WHERE w IN (SELECT w AS x FROM note ORDER BY x DESC LIMIT 1)",
            &[&[2]],
        ),
        (
            "WITH c AS (SELECT w AS x FROM note ORDER BY x DESC LIMIT 1) SELECT x FROM c",
            &[&[40]],
        ),
        (
            "SELECT x FROM (SELECT w AS x FROM note ORDER BY x DESC LIMIT 1) d",
            &[&[40]],
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_pick_the_first_rows_of_a_view() {
    // Arrange
    let cases: [Case; 6] = [
        ("SELECT a FROM seen ORDER BY a DESC LIMIT 1", &[&[40]]),
        ("SELECT a AS x FROM seen ORDER BY x DESC LIMIT 1", &[&[40]]),
        (
            "SELECT s.a FROM seen s ORDER BY s.a LIMIT 2",
            &[&[10], &[20]],
        ),
        ("SELECT id AS x FROM seen ORDER BY x DESC LIMIT 1", &[&[4]]),
        ("SELECT a FROM seen_keys ORDER BY a DESC LIMIT 1", &[&[40]]),
        (
            "SELECT id FROM note WHERE w = (SELECT a FROM seen ORDER BY a DESC LIMIT 1)",
            &[&[2]],
        ),
    ];
    let fixture = fixture();
    for sql in [
        "CREATE VIEW seen AS SELECT id, w AS a FROM note",
        "CREATE VIEW seen_keys AS SELECT w AS a FROM loose",
    ] {
        fixture.execute(sql).expect("view");
    }

    // Act
    let actual = cases
        .iter()
        .map(|(sql, _)| (*sql, fixture.rows(sql)))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_write_the_value_that_a_renamed_column_sorts_first() {
    // Arrange
    let fixture = fixture();

    // Act
    fixture
        .execute(
            "UPDATE keyed SET w = (SELECT w AS w FROM note ORDER BY w DESC LIMIT 1) WHERE id = 1",
        )
        .expect("update");
    fixture
        .execute(
            "UPDATE keyed SET w = (SELECT h AS x FROM note ORDER BY x DESC LIMIT 1) WHERE id = 2",
        )
        .expect("update");
    fixture
        .execute("DELETE FROM keyed WHERE id = (SELECT h AS x FROM note WHERE h < 4 ORDER BY x DESC LIMIT 1)")
        .expect("delete");
    let kept = fixture.rows("SELECT id, w FROM keyed ORDER BY id");

    // Assert
    assert_eq!(kept, integers(&[&[1, 40], &[2, 4]]));
}

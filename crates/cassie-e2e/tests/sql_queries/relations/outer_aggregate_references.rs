//! An aggregate that reads only columns of an enclosing query belongs to that
//! query. Cassie refuses it where PostgreSQL does, and elsewhere unless each
//! row of the group gives the same answer. Expected rows come from PostgreSQL
//! 18.6 unless a test says otherwise.

use super::outer_id_references::answer;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 8] = [
    "CREATE TABLE a (id INT PRIMARY KEY, k INT)",
    "CREATE TABLE n (k INT, r INT)",
    "CREATE TABLE n1 (k INT)",
    "CREATE TABLE g (k INT, v INT)",
    "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30)",
    "INSERT INTO n VALUES (1, 2), (2, 9), (3, 3)",
    "INSERT INTO n1 VALUES (7)",
    "INSERT INTO g VALUES (1, 5), (1, 6), (2, 7)",
];

fn fixture() -> SqlFixture {
    sql_fixture("outer-aggregate-references", &SETUP)
}

fn answers<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let fixture = fixture();
    cases
        .iter()
        .map(|(sql, _)| (*sql, answer(&fixture, sql)))
        .collect()
}

fn expected<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, (*rows).to_owned()))
        .collect()
}

#[test]
fn should_refuse_an_outer_aggregate_where_its_query_takes_none() {
    // Arrange
    let cases = [
        (
            "SELECT k FROM a WHERE k = (SELECT max(a.k) FROM n)",
            "42803",
        ),
        (
            "SELECT k FROM a WHERE EXISTS (SELECT max(a.k) FROM n)",
            "42803",
        ),
        (
            "SELECT count(*) FROM a JOIN n ON n.k = (SELECT max(a.id) FROM n1)",
            "42803",
        ),
        (
            "SELECT x.m FROM a, LATERAL (SELECT max(a.k) AS m FROM n) x",
            "42803",
        ),
        ("SELECT k FROM a WHERE (SELECT sum(id) FROM n) > 0", "42803"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_refuse_an_outer_aggregate_that_a_single_row_would_answer_differently() {
    // Arrange
    // PostgreSQL aggregates the outer rows here, which Cassie does not.
    let cases = [
        ("SELECT (SELECT max(a.k) FROM n1) FROM a", "0A000"),
        ("SELECT (SELECT sum(id)) FROM a", "0A000"),
        (
            "SELECT k, (SELECT sum(g.k)) FROM g GROUP BY k ORDER BY k",
            "0A000",
        ),
        (
            "SELECT k, (SELECT max(g.k) FROM n) FROM g GROUP BY k",
            "0A000",
        ),
        (
            "SELECT k, (SELECT bool_and(g.k > 0)) FROM g GROUP BY ROLLUP (k)",
            "0A000",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_an_outer_aggregate_of_the_grouping_columns() {
    // Arrange
    let cases = [
        (
            "SELECT k FROM a GROUP BY k HAVING (SELECT max(a.k)) > 10 ORDER BY k",
            "20 30",
        ),
        (
            "SELECT k FROM a GROUP BY k ORDER BY (SELECT max(a.k)) DESC",
            "30 20 10",
        ),
        (
            "SELECT k, (SELECT max(g.k)) FROM g GROUP BY k ORDER BY k",
            "1|1 2|2",
        ),
        (
            "SELECT k, (SELECT max(g.k) FILTER (WHERE g.k > 1)) FROM g GROUP BY k ORDER BY k",
            "1|- 2|2",
        ),
        (
            "SELECT k, (SELECT count(DISTINCT g.k)) FROM g GROUP BY k ORDER BY k",
            "1|1 2|1",
        ),
        (
            "SELECT k, (SELECT max(g.k)) AS m FROM g GROUP BY 1 ORDER BY k",
            "1|1 2|2",
        ),
        (
            "SELECT id, (SELECT min(id)) FROM a GROUP BY id ORDER BY id",
            "1|1 2|2 3|3",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_keep_a_window_over_an_outer_id_in_its_subquery() {
    // Arrange
    let cases = [(
        "SELECT id, (SELECT sum(id) OVER () FROM n1) FROM a ORDER BY id",
        "1|1 2|2 3|3",
    )];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

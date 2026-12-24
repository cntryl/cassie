//! A qualifier in a subquery means the relation of exactly that name, although
//! an inner relation's name differs from it only in case. Expected rows come
//! from PostgreSQL 18.6.

use super::outer_id_references::answer;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 12] = [
    "CREATE TABLE \"Mix\" (u INT, v INT)",
    "CREATE TABLE mix (u INT, w INT)",
    "CREATE TABLE oth (u INT, w INT)",
    "CREATE TABLE \"Tag\" (id INT, n INT)",
    "CREATE TABLE tag (tag_id INT)",
    "INSERT INTO \"Mix\" VALUES (1, 10), (2, 20)",
    "INSERT INTO mix VALUES (1, 100), (5, 500)",
    "INSERT INTO oth VALUES (1, 100)",
    "INSERT INTO \"Tag\" VALUES (1, 11), (2, 22)",
    "INSERT INTO tag VALUES (2)",
    "CREATE VIEW unmatched AS SELECT v FROM \"Mix\" WHERE NOT EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)",
    "CREATE VIEW paired AS SELECT v, (SELECT mix.w FROM mix WHERE mix.u = \"Mix\".u) AS w FROM \"Mix\"",
];

fn fixture() -> SqlFixture {
    let mut fixture = sql_fixture("case-twin-outer-references", &[]);
    // Schemas are told apart only in a started database.
    fixture.cassie.startup().expect("start Cassie");
    fixture.session = fixture.cassie.create_session("tester", None);
    for sql in &SETUP {
        fixture.execute(sql).expect("setup");
    }
    fixture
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
fn should_read_a_quoted_outer_table_beside_an_inner_one_of_another_case() {
    // Arrange
    let cases = [
        ("SELECT v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u) ORDER BY v", "10"),
        ("SELECT v FROM \"Mix\" WHERE NOT EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u) ORDER BY v", "20"),
        ("SELECT v, (SELECT max(mix.w) FROM mix WHERE mix.u = \"Mix\".u) AS w FROM \"Mix\" ORDER BY v", "10|100 20|-"),
        ("SELECT v FROM \"Mix\" WHERE 100 IN (SELECT mix.w FROM mix WHERE mix.u = \"Mix\".u) ORDER BY v", "10"),
        ("SELECT \"Mix\".v, x.w FROM \"Mix\" CROSS JOIN LATERAL (SELECT w FROM mix WHERE mix.u = \"Mix\".u) x ORDER BY \"Mix\".v", "10|100"),
        ("SELECT v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM oth WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)) ORDER BY v", "10"),
        ("SELECT \"Mix\".u, \"Mix\".v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)", "1|10"),
        // `*` of a table without an `id` shows the row identity too, so it is read through a list.
        ("SELECT x.u, x.v FROM (SELECT \"Mix\".* FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)) x", "1|10"),
        ("SELECT x.v FROM \"Mix\" CROSS JOIN (SELECT \"Mix\".v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)) x ORDER BY x.v", "10 10"),
        ("SELECT v FROM \"Mix\" WHERE EXISTS (WITH mix AS (SELECT u FROM oth) SELECT 1 FROM mix WHERE mix.u = \"Mix\".u) ORDER BY v", "10"),
        ("SELECT v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM public.mix WHERE mix.u = \"Mix\".u) ORDER BY v", "10"),
        ("SELECT v FROM public.\"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u) ORDER BY v", "10"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_a_lower_case_outer_table_beside_a_quoted_inner_one() {
    // Arrange
    let cases = [
        ("SELECT w FROM mix WHERE NOT EXISTS (SELECT 1 FROM \"Mix\" WHERE \"Mix\".v = mix.w) ORDER BY w", "100 500"),
        ("SELECT w FROM mix WHERE EXISTS (SELECT 1 FROM \"Mix\" WHERE \"Mix\".u + 4 = mix.u) ORDER BY w", "500"),
        ("SELECT w FROM mix WHERE EXISTS (SELECT 1 FROM oth AS \"MIX\" WHERE \"MIX\".w = mix.w) ORDER BY w", "100"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_outer_row_of_a_quoted_table_read_again_inside() {
    // Arrange
    let cases = [(
        "SELECT v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM \"Mix\" AS z WHERE z.v > \"Mix\".v) ORDER BY v",
        "10",
    )];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_keep_aliases_apart_that_differ_in_case() {
    // Arrange
    let cases = [
        ("SELECT v FROM \"Mix\" AS \"P\" WHERE EXISTS (SELECT 1 FROM mix AS p WHERE p.u = \"P\".u) ORDER BY v", "10"),
        ("SELECT v FROM \"Mix\" AS p WHERE EXISTS (SELECT 1 FROM mix AS \"P\" WHERE \"P\".u = p.u) ORDER BY v", "10"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_id_of_a_quoted_outer_table_beside_its_twin() {
    // Arrange
    let cases = [
        ("SELECT n FROM \"Tag\" WHERE EXISTS (SELECT 1 FROM tag WHERE tag_id = id) ORDER BY n", "22"),
        ("SELECT n FROM \"Tag\" WHERE EXISTS (SELECT 1 FROM tag WHERE tag_id = \"Tag\".id) ORDER BY n", "22"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_stored_views_that_hold_case_twins() {
    // Arrange
    let cases = [
        ("SELECT v FROM unmatched ORDER BY v", "20"),
        ("SELECT v, w FROM paired ORDER BY v", "10|100 20|-"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

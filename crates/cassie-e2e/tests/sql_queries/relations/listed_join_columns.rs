//! A column list over a join names the declared `id` of one table, also where
//! another table of the join has a hidden row identity (#2483). Expected rows
//! come from PostgreSQL 18.6.

use super::outer_id_references::answer;
use super::support_sql_fixture::sql_fixture;

/// `gi` declares an `id`, `g` and `h` do not.
const SETUP: [&str; 7] = [
    "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, n INT)",
    "CREATE TABLE g (x TEXT, y INT)",
    "CREATE TABLE h (x TEXT, m INT)",
    "INSERT INTO gi VALUES (1, 'a', 10), (2, 'b', 20)",
    "INSERT INTO g VALUES ('a', 1), ('b', 3)",
    "INSERT INTO h VALUES ('a', 7), ('b', 8)",
    "CREATE VIEW listed (p, q, r, s) AS SELECT * FROM g JOIN gi USING (x)",
];

fn answers<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let fixture = sql_fixture("listed-join-columns", &SETUP);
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
fn should_read_the_declared_id_through_a_list_over_a_join_with_using() {
    // Arrange
    let cases = [
        (
            "SELECT p, q, r, s FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) ORDER BY p",
            "a|1|1|10 b|3|2|20",
        ),
        (
            "SELECT a.* FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) ORDER BY p",
            "a|1|1|10 b|3|2|20",
        ),
        (
            "SELECT a.r FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE a.r = 2",
            "2",
        ),
        (
            "SELECT count(*), max(r) FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE r > 0",
            "2|2",
        ),
        (
            "SELECT p, r FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r) ORDER BY p",
            "a|1 b|2",
        ),
        (
            "SELECT id, n FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q) ORDER BY n",
            "1|10 2|20",
        ),
        (
            "SELECT p, r FROM (SELECT * FROM g LEFT JOIN gi USING (x)) a(p, q, r, s) ORDER BY p",
            "a|1 b|2",
        ),
        (
            "SELECT p, q, r, s, t FROM (SELECT * FROM g JOIN h USING (x) JOIN gi USING (x)) a(p, q, r, s, t) ORDER BY p",
            "a|1|7|1|10 b|3|8|2|20",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_declared_id_through_a_list_over_a_with_query() {
    // Arrange
    let cases = [
        (
            "WITH c AS (SELECT * FROM g JOIN gi USING (x)) SELECT a.r FROM c a(p, q, r, s) ORDER BY a.r",
            "1 2",
        ),
        (
            "WITH c AS (SELECT * FROM g JOIN gi USING (x)) SELECT p, q, r, s FROM c a(p, q, r, s) ORDER BY p",
            "a|1|1|10 b|3|2|20",
        ),
        (
            "WITH a(p, q, r, s) AS (SELECT * FROM g JOIN gi USING (x)) SELECT p, q, r, s FROM a ORDER BY p",
            "a|1|1|10 b|3|2|20",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_declared_id_first_in_a_join_with_using() {
    // Arrange
    let cases = [
        (
            "SELECT p, q, r, s FROM (SELECT * FROM gi JOIN g USING (x)) a(p, q, r, s) ORDER BY p",
            "a|1|10|1 b|2|20|3",
        ),
        ("SELECT r, s FROM listed ORDER BY r", "1|10 2|20"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_declared_id_of_a_join_with_on() {
    // Arrange
    let cases = [
        (
            "SELECT p, q, r, s, t FROM (SELECT * FROM g JOIN gi ON gi.x = g.x) a(p, q, r, s, t) ORDER BY p",
            "a|1|1|a|10 b|3|2|b|20",
        ),
        (
            "SELECT p, q, r, s, t FROM (SELECT * FROM gi JOIN g ON gi.x = g.x) a(p, q, r, s, t) ORDER BY p",
            "1|a|10|a|1 2|b|20|b|3",
        ),
        (
            "SELECT id, n FROM (SELECT * FROM g JOIN gi ON gi.x = g.x) a ORDER BY id",
            "1|10 2|20",
        ),
        (
            "SELECT id, n FROM (SELECT * FROM gi JOIN g ON gi.x = g.x) a ORDER BY id",
            "1|10 2|20",
        ),
        (
            "WITH c AS (SELECT * FROM g JOIN gi ON gi.x = g.x) SELECT a.s FROM c a(p, q, r, s, t) ORDER BY a.s",
            "a b",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

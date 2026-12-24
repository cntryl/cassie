//! An aggregate that reads only columns of an enclosing query belongs to that
//! query, so a write refuses it before it changes anything. Expected rows and
//! states come from PostgreSQL 18.6.

use super::outer_id_in_writes::answer;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 6] = [
    "CREATE TABLE a (id INT PRIMARY KEY, k INT, w TEXT)",
    "CREATE TABLE n (k INT, r INT)",
    "CREATE TABLE n1 (k INT)",
    "INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y'), (3, 30, 'z')",
    "INSERT INTO n VALUES (1, 2), (2, 9), (3, 3)",
    "INSERT INTO n1 VALUES (7)",
];

const ROWS: &str = "SELECT id, k FROM a ORDER BY id";
const UNCHANGED: &str = "1|10 2|20 3|30";

fn fixture() -> SqlFixture {
    sql_fixture("outer-aggregate-writes", &SETUP)
}

/// What each statement returns and the rows of `a` once it has run.
fn outcomes<'a>(statements: &[&'a str]) -> Vec<(&'a str, String, String)> {
    statements
        .iter()
        .map(|statement| {
            let fixture = fixture();
            let returned = answer(&fixture, statement);
            (*statement, returned, answer(&fixture, ROWS))
        })
        .collect()
}

fn refused<'a>(statements: &[&'a str]) -> Vec<(&'a str, String, String)> {
    statements
        .iter()
        .map(|statement| (*statement, "42803".to_owned(), UNCHANGED.to_owned()))
        .collect()
}

#[test]
fn should_refuse_an_aggregate_of_an_outer_id_in_a_write() {
    // Arrange
    let statements = [
        "DELETE FROM a WHERE id = (SELECT min(id) FROM n)",
        "DELETE FROM a WHERE id IN (SELECT max(id) FROM n)",
        "UPDATE a SET k = (SELECT sum(id) FROM n)",
        "UPDATE a SET k = (SELECT max(id) FROM n) WHERE id = 2",
        "DELETE FROM a WHERE id = (SELECT min(a.id) FROM n)",
        "DELETE FROM a WHERE (SELECT count(DISTINCT id) FROM n) = 1",
        "DELETE FROM a WHERE EXISTS (SELECT 1 FROM n WHERE n.k = (SELECT max(id) FROM n1))",
    ];

    // Act
    let actual = outcomes(&statements);

    // Assert
    assert_eq!(actual, refused(&statements));
}

#[test]
fn should_refuse_an_outer_aggregate_that_only_its_clauses_read() {
    // Arrange
    let statements = [
        "DELETE FROM a WHERE EXISTS (SELECT 1 FROM n WHERE (SELECT count(*) FILTER (WHERE id > 0) FROM n1) > 0)",
        "DELETE FROM a WHERE (SELECT count(1) FILTER (WHERE a.id > 1) FROM n1) > 0",
        "DELETE FROM a WHERE w = (SELECT string_agg(w, ',' ORDER BY id) FROM n)",
        "DELETE FROM a WHERE k = (SELECT max(a.k) FROM n) RETURNING id",
    ];

    // Act
    let actual = outcomes(&statements);

    // Assert
    assert_eq!(actual, refused(&statements));
}

#[test]
fn should_refuse_an_outer_aggregate_in_every_clause_of_a_write() {
    // Arrange
    let statements = [
        "DELETE FROM a WHERE id > 0 RETURNING (SELECT max(id) FROM n)",
        "INSERT INTO a VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET k = (SELECT max(a.id) FROM n)",
        "MERGE INTO a USING n ON n.k = a.id WHEN MATCHED THEN UPDATE SET k = (SELECT max(a.id) FROM n1)",
    ];

    // Act
    let actual = outcomes(&statements);

    // Assert
    assert_eq!(actual, refused(&statements));
}

#[test]
fn should_name_an_ambiguous_argument_before_the_aggregate_it_is_in() {
    // Arrange
    let statements = [
        "UPDATE a SET k = (SELECT max(k) FROM (SELECT 1 AS one) q) FROM n WHERE n.k = a.id",
        "DELETE FROM a USING n WHERE n.k = a.id AND a.k = (SELECT max(k) FROM (SELECT 1 AS one) q)",
        "INSERT INTO a VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET k = (SELECT max(k) FROM (SELECT 1 AS one) q)",
        "MERGE INTO a USING n ON n.k = a.id WHEN MATCHED THEN UPDATE SET k = (SELECT max(k) FROM (SELECT 1 AS one) q)",
    ];
    let expected =
        statements.map(|statement| (statement, "42702".to_owned(), UNCHANGED.to_owned()));

    // Act
    let actual = outcomes(&statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_keep_an_aggregate_with_an_inner_column_in_a_write() {
    // Arrange
    let cases = [
        (
            "DELETE FROM a WHERE id = (SELECT max(n.k + id) - 3 FROM n)",
            "",
        ),
        (
            "UPDATE a SET k = (SELECT count(*) FROM n WHERE n.k <= id)",
            "1|1 2|2 3|3",
        ),
        (
            "UPDATE a SET k = (SELECT sum(r) FROM n WHERE n.k = a.id)",
            "1|2 2|9 3|3",
        ),
    ];

    // Act
    let actual = outcomes(&cases.map(|(statement, _)| statement));

    // Assert
    assert_eq!(
        actual,
        cases.map(|(statement, rows)| (statement, String::new(), rows.to_owned()))
    );
}

//! A write with an alias returns a subquery that reads the written row by that
//! alias. Expected rows come from PostgreSQL 18.6.

use super::outer_id_in_writes::answer;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 4] = [
    "CREATE TABLE t (u INT PRIMARY KEY, v INT)",
    "CREATE TABLE s (u INT, w INT)",
    "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30), (4, 40)",
    "INSERT INTO s VALUES (1, 100), (3, 30)",
];

const ROWS: &str = "SELECT u, v FROM t ORDER BY u";

fn fixture() -> SqlFixture {
    sql_fixture("aliased-returning-writes", &SETUP)
}

/// A statement, what it returns and the rows that are left.
type Case<'a> = (&'a str, &'a str, &'a str);

type Outcome<'a> = (&'a str, String, String);

fn outcomes<'a>(cases: &[Case<'a>]) -> Vec<Outcome<'a>> {
    cases
        .iter()
        .map(|(statement, _, _)| {
            let fixture = fixture();
            let returned = answer(&fixture, statement);
            (*statement, returned, answer(&fixture, ROWS))
        })
        .collect()
}

fn expected<'a>(cases: &[Case<'a>]) -> Vec<Outcome<'a>> {
    cases
        .iter()
        .map(|(statement, returned, rows)| (*statement, (*returned).to_owned(), (*rows).to_owned()))
        .collect()
}

#[test]
fn should_delete_returning_a_correlated_subquery() {
    // Arrange
    let cases = [
        (
            "DELETE FROM t AS o WHERE o.u = 2 RETURNING o.v, (SELECT max(s.w) FROM s WHERE s.u = o.u)",
            "20|-",
            "1|10 3|30 4|40",
        ),
        (
            "DELETE FROM t AS o WHERE o.u = 1 RETURNING (SELECT count(*) FROM t WHERE t.u > o.u)",
            "3",
            "2|20 3|30 4|40",
        ),
        (
            "DELETE FROM t AS o RETURNING o.u, o.u IN (SELECT s.u FROM s WHERE s.u = o.u)",
            "1|Bool(true) 2|Bool(false) 3|Bool(true) 4|Bool(false)",
            "",
        ),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_update_returning_a_correlated_subquery() {
    // Arrange
    let cases = [
        (
            "UPDATE t AS o SET v = 1 WHERE o.u = 3 RETURNING o.*, (SELECT count(*) FROM s WHERE s.u = o.u)",
            "3|1|1",
            "1|10 2|20 3|1 4|40",
        ),
        (
            "UPDATE t AS o SET v = o.v + 1 WHERE o.u = 1 RETURNING o.v, (SELECT count(*) FROM s WHERE EXISTS (SELECT 1 FROM s z WHERE z.u = o.u))",
            "11|2",
            "1|11 2|20 3|30 4|40",
        ),
        (
            "UPDATE t AS o SET v = 0 WHERE o.u = 4 RETURNING coalesce((SELECT max(s.w) FROM s WHERE s.u = o.u), -1)",
            "-1",
            "1|10 2|20 3|30 4|0",
        ),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_return_a_correlated_subquery_from_a_joined_write() {
    // Arrange
    let cases = [
        (
            "DELETE FROM t AS o USING s AS x WHERE x.u = o.u RETURNING o.*, (SELECT count(*) FROM s WHERE s.u = o.u)",
            "1|10|1 3|30|1",
            "2|20 4|40",
        ),
        (
            "UPDATE t AS o SET v = x.w FROM s AS x WHERE x.u = o.u RETURNING o.v, (SELECT count(*) FROM s WHERE s.u = o.u)",
            "100|1 30|1",
            "1|100 2|20 3|30 4|40",
        ),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_read_the_alias_of_an_insert_in_a_returning_subquery() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2206-insert-returning-alias",
        &[
            "CREATE TABLE tw (k INT PRIMARY KEY, v INT)",
            "CREATE TABLE s (k INT, w INT)",
        ],
    );

    // Act
    let inserted = fixture.execute(
        "INSERT INTO tw AS i VALUES (8, 1) \
         RETURNING k, (SELECT count(*) FROM s WHERE s.k = i.k)",
    );

    // Assert
    let inserted = inserted.expect("INSERT RETURNING subquery uses the insert alias");
    assert_eq!(inserted.rows(), &[vec![Value::Int64(8), Value::Int64(0)]]);
}

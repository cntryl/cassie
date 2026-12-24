//! The query of an `INSERT` with its own `WITH` list or in parentheses
//! (#2153). The expected rows are those of PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 6] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT DEFAULT 7)",
    "CREATE TABLE src (id INT PRIMARY KEY, v BIGINT)",
    "CREATE TABLE x (id INT PRIMARY KEY, v BIGINT)",
    "CREATE TABLE one (n INT)",
    "INSERT INTO src VALUES (1, 100), (2, 200)",
    "INSERT INTO x VALUES (9, 900)",
];

const HELD: &str = "SELECT id, v FROM held ORDER BY id";
const ONE: &str = "SELECT n FROM one ORDER BY n";

type Rows = &'static [&'static [i64]];

/// A statement, the rows it returns, a query over its effect and its rows.
type Case = (&'static str, Rows, &'static str, Rows);

const WITH_LISTS: [Case; 10] = [
    (
        "INSERT INTO held (id, v) WITH x AS (SELECT id + 30 AS id, v FROM src) \
         SELECT id, v FROM x",
        &[],
        HELD,
        &[&[31, 100], &[32, 200]],
    ),
    (
        "INSERT INTO held WITH x AS (SELECT id + 30 AS id, v FROM src) SELECT * FROM x",
        &[],
        HELD,
        &[&[31, 100], &[32, 200]],
    ),
    (
        "INSERT INTO one WITH w AS (SELECT 1 AS n) SELECT * FROM w",
        &[],
        ONE,
        &[&[1]],
    ),
    (
        "INSERT INTO held (id, v) WITH x AS (SELECT * FROM src) \
         VALUES ((SELECT max(id) FROM x), 6)",
        &[],
        HELD,
        &[&[2, 6]],
    ),
    (
        "INSERT INTO held AS a (id, v) WITH x AS (SELECT * FROM src) SELECT * FROM x \
         RETURNING a.id",
        &[&[1], &[2]],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    // Outside the query, `x` is the table.
    (
        "INSERT INTO held (id, v) WITH x AS (SELECT * FROM src) SELECT * FROM x \
         RETURNING (SELECT count(*) FROM x)",
        &[&[1], &[1]],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "INSERT INTO held (id, v) WITH x AS (SELECT 9 AS id) SELECT id, 1 FROM x \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT count(*) FROM x) RETURNING v",
        &[&[1]],
        HELD,
        &[&[9, 1]],
    ),
    (
        "WITH a AS (SELECT * FROM src) INSERT INTO held (id, v) \
         WITH x AS (SELECT * FROM a) SELECT * FROM x",
        &[],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "WITH x AS (SELECT * FROM src) INSERT INTO held (id, v) \
         WITH x AS (SELECT 50 AS id, 1 AS v) SELECT * FROM x RETURNING (SELECT count(*) FROM x)",
        &[&[2]],
        HELD,
        &[&[50, 1]],
    ),
    (
        "INSERT INTO held (id, v) WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL \
         SELECT n + 1 FROM r WHERE n < 3) SELECT n, n FROM r",
        &[],
        HELD,
        &[&[1, 1], &[2, 2], &[3, 3]],
    ),
];

const PARENTHESIZED: [Case; 10] = [
    ("INSERT INTO one (SELECT 1)", &[], ONE, &[&[1]]),
    ("INSERT INTO one (n) (SELECT 1)", &[], ONE, &[&[1]]),
    ("INSERT INTO one ((SELECT 1))", &[], ONE, &[&[1]]),
    (
        "INSERT INTO held (SELECT 1, 2) UNION ALL (SELECT 3, 4)",
        &[],
        HELD,
        &[&[1, 2], &[3, 4]],
    ),
    (
        "INSERT INTO held (id, v) (SELECT id, v FROM src) ON CONFLICT (id) DO NOTHING \
         RETURNING id",
        &[&[1], &[2]],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "INSERT INTO held (VALUES (1, 2), (3, 4))",
        &[],
        HELD,
        &[&[1, 2], &[3, 4]],
    ),
    (
        "INSERT INTO held (TABLE src)",
        &[],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "INSERT INTO held (id, v) (WITH x AS (SELECT * FROM src) SELECT * FROM x)",
        &[],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "INSERT INTO held (id, v) OVERRIDING SYSTEM VALUE (SELECT * FROM src)",
        &[],
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "INSERT INTO held (id, v) SELECT 1, 2 UNION ALL VALUES (3, 4)",
        &[],
        HELD,
        &[&[1, 2], &[3, 4]],
    ),
];

/// Data-changing queries below the top level.
const NESTED_CHANGES: [&str; 2] = [
    "INSERT INTO held (id, v) WITH d AS (DELETE FROM src RETURNING *) SELECT * FROM d",
    "INSERT INTO held (id, v) (WITH d AS (DELETE FROM src RETURNING *) SELECT * FROM d)",
];

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(label, &SETUP)
}

fn ints(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().map(|value| Value::Int64(*value)).collect())
        .collect()
}

type Outcome = (&'static str, Result<[Vec<Vec<Value>>; 2], String>);

fn run(cases: &[Case]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, _, check, _)| {
            let fixture = fixture("insert-query-sources");
            let outcome = fixture
                .execute(sql)
                .map(|result| [result.rows().to_vec(), fixture.rows(check)])
                .map_err(|error| error.to_string());
            (*sql, outcome)
        })
        .collect()
}

fn expectations(cases: &[Case]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, returned, _, stored)| (*sql, Ok([ints(returned), ints(stored)])))
        .collect()
}

#[test]
fn should_read_a_with_list_before_the_query_of_an_insert() {
    // Arrange
    let expected = expectations(&WITH_LISTS);

    // Act
    let actual = run(&WITH_LISTS);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_read_a_parenthesized_query_as_the_source_of_an_insert() {
    // Arrange
    let expected = expectations(&PARENTHESIZED);

    // Act
    let actual = run(&PARENTHESIZED);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_refuse_a_data_changing_query_in_the_query_of_an_insert() {
    // Arrange
    let untouched = [ints(&[]), ints(&[&[1, 100], &[2, 200]])];
    let expected = NESTED_CHANGES
        .map(|sql| (sql, "0A000".to_string(), untouched.clone()))
        .to_vec();

    // Act
    let actual = NESTED_CHANGES
        .map(|sql| {
            let fixture = fixture("insert-query-sources-nested");
            let code = match fixture.execute(sql) {
                Ok(_) => "accepted".to_string(),
                Err(error) => error.sql_state().to_string(),
            };
            let state = [
                fixture.rows(HELD),
                fixture.rows("SELECT id, v FROM src ORDER BY id"),
            ];
            (sql, code, state)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

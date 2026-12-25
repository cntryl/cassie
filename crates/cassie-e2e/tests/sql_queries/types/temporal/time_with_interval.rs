//! A `TIME` compared with an `INTERVAL` is compared as an interval, in a
//! condition, a list, a subquery, a join and a write. The expected rows are those
//! of `PostgreSQL` 18.6.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// A statement and its rows as `1 2`, or as `1:2 3:4` for two columns.
type Case = (&'static str, &'static str);

const SETUP: [&str; 4] = [
    "CREATE TABLE a (id INT PRIMARY KEY, tm TIME, iv INTERVAL)",
    "CREATE TABLE b (k INT PRIMARY KEY, v INTERVAL, w TIME)",
    "INSERT INTO a VALUES (1, '08:00', '9 hours'), (2, '10:00', '10 hours'), \
     (3, '23:59:59', '1 day'), (4, NULL, '1 hour'), (5, '24:00', '1 day')",
    "INSERT INTO b VALUES (1, '8 hours', '08:00'), (2, '10:00:00', '09:00'), \
     (3, '1 day', '24:00'), (4, '-1 hour', '01:00'), (5, NULL, NULL)",
];

const INDEXES: [&str; 4] = [
    "CREATE INDEX a_tm ON a (tm)",
    "CREATE INDEX a_iv ON a (iv)",
    "CREATE INDEX b_v ON b (v)",
    "CREATE INDEX b_w ON b (w)",
];

const CONDITIONS: [Case; 14] = [
    ("SELECT id FROM a WHERE tm < iv ORDER BY id", "1 3"),
    ("SELECT id FROM a WHERE tm <= iv ORDER BY id", "1 2 3 5"),
    ("SELECT id FROM a WHERE tm = iv ORDER BY id", "2 5"),
    ("SELECT id FROM a WHERE tm <> iv ORDER BY id", "1 3"),
    ("SELECT id FROM a WHERE iv > tm ORDER BY id", "1 3"),
    (
        "SELECT id FROM a WHERE tm IS DISTINCT FROM iv ORDER BY id",
        "1 3 4",
    ),
    (
        "SELECT id FROM a WHERE tm = INTERVAL '10 hours' ORDER BY id",
        "2",
    ),
    (
        "SELECT id FROM a WHERE tm < INTERVAL '10 hours' ORDER BY id",
        "1",
    ),
    (
        "SELECT id FROM a WHERE tm > INTERVAL '-1 hour' ORDER BY id",
        "1 2 3 5",
    ),
    (
        "SELECT id FROM a WHERE tm < INTERVAL '2 days' ORDER BY id",
        "1 2 3 5",
    ),
    (
        "SELECT id FROM a WHERE tm BETWEEN INTERVAL '9 hours' AND INTERVAL '1 day' ORDER BY id",
        "2 3 5",
    ),
    (
        "SELECT id FROM a WHERE tm NOT BETWEEN TIME '09:00' AND INTERVAL '23 hours' ORDER BY id",
        "1 3 5",
    ),
    ("SELECT id FROM a WHERE iv = TIME '10:00' ORDER BY id", "2"),
    (
        "SELECT id FROM a WHERE iv < TIME '09:30' ORDER BY id",
        "1 4",
    ),
];

const LISTS: [Case; 9] = [
    (
        "SELECT id FROM a WHERE tm IN (INTERVAL '10 hours', INTERVAL '1 day') ORDER BY id",
        "2 5",
    ),
    (
        "SELECT id FROM a WHERE tm IN (INTERVAL '10 hours', TIME '08:00') ORDER BY id",
        "1 2",
    ),
    (
        "SELECT id FROM a WHERE tm NOT IN (INTERVAL '10 hours', INTERVAL '1 day') ORDER BY id",
        "1 3",
    ),
    (
        "SELECT id FROM a WHERE iv IN (TIME '09:00', tm) ORDER BY id",
        "1 2 5",
    ),
    (
        "SELECT id FROM a WHERE tm IN (SELECT v FROM b) ORDER BY id",
        "1 2 5",
    ),
    (
        "SELECT id FROM a WHERE tm NOT IN (SELECT v FROM b WHERE k < 5) ORDER BY id",
        "3",
    ),
    (
        "SELECT id FROM a WHERE tm > ALL (SELECT v FROM b WHERE k IN (1, 4)) ORDER BY id",
        "2 3 5",
    ),
    (
        "SELECT id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE v = a.tm) ORDER BY id",
        "1 2 5",
    ),
    (
        "SELECT id, CASE tm WHEN INTERVAL '10 hours' THEN 1 WHEN TIME '08:00' THEN 2 ELSE 0 END \
         FROM a ORDER BY id",
        "1:2 2:1 3:0 4:0 5:0",
    ),
];

const JOINS: [Case; 10] = [
    (
        "SELECT id, k FROM a JOIN b ON tm = v ORDER BY id, k",
        "1:1 2:2 5:3",
    ),
    (
        "SELECT id, k FROM b JOIN a ON v = tm ORDER BY id, k",
        "1:1 2:2 5:3",
    ),
    (
        "SELECT id, k FROM a JOIN b ON iv = w ORDER BY id, k",
        "1:2 3:3 4:4 5:3",
    ),
    (
        "SELECT id, k FROM a, b WHERE tm = v ORDER BY id, k",
        "1:1 2:2 5:3",
    ),
    (
        "SELECT id, k FROM a JOIN b ON id = k AND tm = v ORDER BY id",
        "1:1 2:2",
    ),
    (
        "SELECT id, k FROM a JOIN b ON tm = v WHERE k = 2 ORDER BY id",
        "2:2",
    ),
    (
        "SELECT id, k FROM a JOIN b ON tm IS NOT DISTINCT FROM v ORDER BY id, k",
        "1:1 2:2 4:5 5:3",
    ),
    (
        "SELECT id, coalesce(k, 0) FROM a LEFT JOIN b ON tm = v ORDER BY id",
        "1:1 2:2 3:0 4:0 5:3",
    ),
    (
        "SELECT id, k FROM a JOIN b ON tm < v ORDER BY id, k",
        "1:2 1:3 2:3 3:3",
    ),
    (
        "SELECT id, k FROM (SELECT id, k FROM a JOIN b ON tm = v LIMIT 9) j ORDER BY id",
        "1:1 2:2 5:3",
    ),
];

/// The rows of `sql`, or its error, so that one failure does not hide another.
fn read(fixture: &SqlFixture, sql: &str) -> String {
    let result = match fixture.execute(sql) {
        Ok(result) => result,
        Err(error) => return error.to_string(),
    };
    let number = |value: &Value| {
        value
            .as_i64()
            .map_or_else(|| format!("{value:?}"), |number| number.to_string())
    };
    let row = |row: &Vec<Value>| row.iter().map(number).collect::<Vec<_>>().join(":");
    result.rows().iter().map(row).collect::<Vec<_>>().join(" ")
}

fn outcomes(fixture: &SqlFixture, cases: &[Case]) -> Vec<(&'static str, String)> {
    cases
        .iter()
        .map(|(sql, _)| (*sql, read(fixture, sql)))
        .collect()
}

fn expected(cases: &[Case]) -> Vec<(&'static str, String)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, (*rows).to_owned()))
        .collect()
}

#[test]
fn should_compare_a_time_with_an_interval() {
    // Arrange
    let fixture = sql_fixture("time-with-interval-conditions", &SETUP);

    // Act
    let found = outcomes(&fixture, &CONDITIONS);

    // Assert
    assert_eq!(found, expected(&CONDITIONS));
}

#[test]
fn should_find_a_time_among_intervals() {
    // Arrange
    let fixture = sql_fixture("time-with-interval-lists", &SETUP);

    // Act
    let found = outcomes(&fixture, &LISTS);

    // Assert
    assert_eq!(found, expected(&LISTS));
}

#[test]
fn should_join_a_time_with_an_interval() {
    // Arrange
    let fixture = sql_fixture("time-with-interval-joins", &SETUP);

    // Act
    let found = outcomes(&fixture, &JOINS);

    // Assert
    assert_eq!(found, expected(&JOINS));
}

#[test]
fn should_join_the_other_forms_of_a_time_with_an_interval() {
    // Arrange
    let fixture = sql_fixture(
        "time-with-interval-forms",
        &[
            "CREATE DOMAIN shift AS TIME",
            "CREATE TABLE a (id INT PRIMARY KEY, short TIME(3), start shift)",
            "CREATE TABLE b (k INT PRIMARY KEY, v INTERVAL)",
            "INSERT INTO a VALUES (1, '08:00:00.1234', '09:00'), (2, '10:00', '10:00')",
            "INSERT INTO b VALUES (1, '08:00:00.123'), (2, '10 hours')",
        ],
    );

    // Act
    let found = [
        read(
            &fixture,
            "SELECT id, k FROM a JOIN b ON short = v ORDER BY id",
        ),
        read(
            &fixture,
            "SELECT id, k FROM a JOIN b ON start = v ORDER BY id",
        ),
    ];

    // Assert
    assert_eq!(found, ["1:1 2:2", "2:2"]);
}

#[test]
fn should_compare_an_indexed_time_with_an_interval() {
    // Arrange
    let setup = [SETUP, INDEXES].concat();
    let fixture = sql_fixture("time-with-interval-indexes", &setup);

    // Act
    let found = [&CONDITIONS[..], &LISTS, &JOINS].map(|cases| outcomes(&fixture, cases));

    // Assert
    assert_eq!(
        found,
        [expected(&CONDITIONS), expected(&LISTS), expected(&JOINS)]
    );
}

#[test]
fn should_order_a_limited_range_of_an_indexed_time_by_an_interval() {
    // Arrange
    let setup = [SETUP, INDEXES].concat();
    let fixture = sql_fixture("time-with-interval-limited-range", &setup);
    let sql = "SELECT id FROM a WHERE tm > INTERVAL '9 hours' ORDER BY tm DESC LIMIT 2";

    // Act
    let found = read(&fixture, sql);

    // Assert
    assert_eq!(found, "5 3");
}

#[test]
fn should_change_the_rows_whose_time_matches_an_interval() {
    // Arrange
    let fixture = sql_fixture("time-with-interval-writes", &SETUP);

    // Act
    let written = [
        "UPDATE a SET id = id + 10 FROM b WHERE tm = v",
        "DELETE FROM b WHERE w < INTERVAL '2 hours'",
        "DELETE FROM b USING a WHERE tm = v AND id > 11",
    ]
    .map(|sql| match fixture.execute(sql) {
        Ok(result) => result.command().to_owned(),
        Err(error) => error.to_string(),
    });

    // Assert
    assert_eq!(written, ["UPDATE 3", "DELETE 1", "DELETE 2"]);
    assert_eq!(
        [
            read(&fixture, "SELECT id FROM a ORDER BY id"),
            read(&fixture, "SELECT k FROM b ORDER BY k"),
        ],
        ["3 4 11 12 15", "1 5"]
    );
}

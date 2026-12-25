//! A join and a set operation compare a date, a `timestamp` and a `timestamptz`
//! in the time zone of the session, as `PostgreSQL` does (#2167). The expected
//! rows are those of `PostgreSQL` 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const TABLES: [&str; 5] = [
    "SET TIME ZONE 'Europe/Berlin'",
    "CREATE TABLE a (id INT PRIMARY KEY, t TIMESTAMP, z TIMESTAMPTZ, d DATE)",
    "CREATE TABLE b (id INT PRIMARY KEY, t TIMESTAMP, z TIMESTAMPTZ, d DATE)",
    "INSERT INTO a VALUES \
     (1, '2026-01-02 03:04:05', '2026-01-02 03:04:05+00', '2026-01-02'), \
     (2, '2026-01-02 00:00:00', '2026-01-02 00:00:00+00', '2026-01-03'), \
     (3, NULL, NULL, NULL)",
    "INSERT INTO b VALUES \
     (1, '2026-01-02 03:04:05', '2026-01-02 02:04:05+00', '2026-01-02'), \
     (2, '2026-01-03 00:00:00', '2026-01-01 23:00:00+00', '2026-01-02'), \
     (3, NULL, NULL, NULL)",
];

const FIRST: &str = "2026-01-02 00:00:00+01";
const SECOND: &str = "2026-01-02 03:04:05+01";
const THIRD: &str = "2026-01-03 00:00:00+01";
const ZONED: &str = "timestamp with time zone";

fn tables(label: &str) -> SqlFixture {
    sql_fixture(label, &TABLES)
}

fn run(fixture: &SqlFixture, sql: &str) {
    if let Err(error) = fixture.execute(sql) {
        panic!("statement failed: {sql}: {error}");
    }
}

/// The two ids of each joined row, with 0 for a side without a row, in order.
fn pairs(fixture: &SqlFixture, sql: &str) -> Vec<(i64, i64)> {
    let id = |value: &Value| match value {
        Value::Int64(id) => *id,
        Value::Null => 0,
        other => panic!("not an id: {other:?}"),
    };
    let mut pairs = fixture
        .rows(sql)
        .iter()
        .map(|row| (id(&row[0]), id(&row[1])))
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    pairs
}

/// The cells of each row, joined by `|`.
fn lines(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    let text = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Int64(integer) => integer.to_string(),
        Value::Null => "NULL".to_string(),
        other => format!("{other:?}"),
    };
    fixture
        .rows(sql)
        .iter()
        .map(|row| row.iter().map(text).collect::<Vec<_>>().join("|"))
        .collect()
}

#[test]
fn should_join_a_timestamp_with_a_timestamptz_in_utc() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2167-utc",
        &[
            "SET TIME ZONE 'UTC'",
            "CREATE TABLE a (id INT PRIMARY KEY, t TIMESTAMP, z TIMESTAMPTZ)",
            "CREATE TABLE b (id INT PRIMARY KEY, t TIMESTAMP, z TIMESTAMPTZ)",
            "INSERT INTO a VALUES (1, '2026-01-02 03:04:05', '2026-01-02 03:04:05+00')",
            "INSERT INTO b VALUES (1, '2026-01-02 03:04:05', '2026-01-02 03:04:05+00')",
        ],
    );

    // Act
    let joined = pairs(&fixture, "SELECT a.id, b.id FROM a JOIN b ON a.t = b.z");
    let united = fixture.rows("SELECT count(*) FROM (SELECT z FROM a UNION SELECT t FROM b) q");

    // Assert
    assert_eq!(joined, [(1, 1)]);
    assert_eq!(united, vec![vec![Value::Int64(1)]]);
}

#[test]
fn should_join_the_instants_of_the_session_zone_in_either_order() {
    // Arrange
    let fixture = tables("issue-2167-zone");

    // Act
    let forward = pairs(&fixture, "SELECT a.id, b.id FROM a JOIN b ON a.t = b.z");
    let backward = pairs(&fixture, "SELECT a.id, b.id FROM a JOIN b ON b.z = a.t");

    // Assert
    assert_eq!(forward, [(1, 1), (2, 2)]);
    assert_eq!(backward, [(1, 1), (2, 2)]);
}

#[test]
fn should_join_a_date_with_the_midnight_of_either_timestamp() {
    // Arrange
    let fixture = tables("issue-2167-date");

    // Act
    let local = pairs(&fixture, "SELECT a.id, b.id FROM a JOIN b ON a.d = b.t");
    let zoned = pairs(&fixture, "SELECT a.id, b.id FROM a JOIN b ON a.d = b.z");

    // Assert
    assert_eq!(local, [(2, 2)]);
    assert_eq!(zoned, [(1, 2)]);
}

#[test]
fn should_keep_the_rows_without_a_partner_in_outer_joins() {
    // Arrange
    let fixture = tables("issue-2167-outer");

    // Act
    let left = pairs(
        &fixture,
        "SELECT a.id, b.id FROM a LEFT JOIN b ON a.t = b.z",
    );
    let right = pairs(
        &fixture,
        "SELECT a.id, b.id FROM a RIGHT JOIN b ON a.t = b.z",
    );
    let full = pairs(
        &fixture,
        "SELECT a.id, b.id FROM a FULL JOIN b ON a.t = b.z",
    );

    // Assert
    assert_eq!(left, [(1, 1), (2, 2), (3, 0)]);
    assert_eq!(right, [(0, 3), (1, 1), (2, 2)]);
    assert_eq!(full, [(0, 3), (1, 1), (2, 2), (3, 0)]);
}

#[test]
fn should_join_a_mixed_key_beside_another_key() {
    // Arrange
    let fixture = tables("issue-2167-two-keys");

    // Act
    let rows = pairs(
        &fixture,
        "SELECT a.id, b.id FROM a JOIN b ON a.t = b.z AND a.d = b.t",
    );

    // Assert
    assert_eq!(rows, [(2, 2)]);
}

#[test]
fn should_join_within_a_row_limit_with_an_index_on_either_column() {
    // Arrange
    let indexed = [
        ["CREATE INDEX a_t ON a (t)"].as_slice(),
        ["CREATE INDEX b_z ON b (z)"].as_slice(),
        ["CREATE INDEX a_t ON a (t)", "CREATE INDEX b_z ON b (z)"].as_slice(),
        [].as_slice(),
    ];

    for (number, indexes) in indexed.into_iter().enumerate() {
        let fixture = tables(&format!("issue-2167-index-{number}"));
        for index in indexes {
            run(&fixture, index);
        }

        // Act
        let rows = pairs(
            &fixture,
            "SELECT a.id, b.id FROM a JOIN b ON a.t = b.z LIMIT 10",
        );

        // Assert
        assert_eq!(rows, [(1, 1), (2, 2)], "with {indexes:?}");
    }
}

/// A control: semi and anti joins compare the instants already.
#[test]
fn should_keep_the_rows_of_semi_joins_across_the_types() {
    // Arrange
    let fixture = tables("issue-2167-semi");

    // Act
    let listed = lines(
        &fixture,
        "SELECT id FROM a WHERE t IN (SELECT z FROM b) ORDER BY id",
    );
    let missing = lines(
        &fixture,
        "SELECT id FROM a WHERE NOT EXISTS (SELECT 1 FROM b WHERE b.z = a.t) ORDER BY id",
    );

    // Assert
    assert_eq!(listed, ["1", "2"]);
    assert_eq!(missing, ["3"]);
}

#[test]
fn should_unite_a_timestamp_with_a_timestamptz_as_one_instant() {
    // Arrange
    let fixture = tables("issue-2167-union");
    let expected = [
        format!("{FIRST}|{ZONED}"),
        format!("{SECOND}|{ZONED}"),
        format!("NULL|{ZONED}"),
    ];

    // Act
    let local_first = lines(
        &fixture,
        "SELECT CAST(v AS TEXT), CAST(pg_typeof(v) AS TEXT) \
         FROM (SELECT t AS v FROM a UNION SELECT z FROM b) q ORDER BY v",
    );
    let zoned_first = lines(
        &fixture,
        "SELECT CAST(v AS TEXT), CAST(pg_typeof(v) AS TEXT) \
         FROM (SELECT z AS v FROM b UNION SELECT t FROM a) q ORDER BY v",
    );

    // Assert
    assert_eq!(local_first, expected);
    assert_eq!(zoned_first, expected);
}

#[test]
fn should_unite_a_date_with_either_timestamp_at_midnight() {
    // Arrange
    let fixture = tables("issue-2167-union-date");

    // Act
    let zoned = lines(
        &fixture,
        "SELECT CAST(v AS TEXT), CAST(pg_typeof(v) AS TEXT) \
         FROM (SELECT d AS v FROM a UNION SELECT z FROM b) q ORDER BY v",
    );
    let local = lines(
        &fixture,
        "SELECT CAST(v AS TEXT), CAST(pg_typeof(v) AS TEXT) \
         FROM (SELECT d AS v FROM a UNION SELECT t FROM b) q ORDER BY v",
    );

    // Assert
    assert_eq!(
        zoned,
        [
            format!("{FIRST}|{ZONED}"),
            format!("{SECOND}|{ZONED}"),
            format!("{THIRD}|{ZONED}"),
            format!("NULL|{ZONED}"),
        ]
    );
    assert_eq!(
        local,
        [
            "2026-01-02 00:00:00|timestamp without time zone",
            "2026-01-02 03:04:05|timestamp without time zone",
            "2026-01-03 00:00:00|timestamp without time zone",
            "NULL|timestamp without time zone",
        ]
    );
}

#[test]
fn should_intersect_the_instants_of_both_types() {
    // Arrange
    let fixture = tables("issue-2167-intersect");

    // Act
    let common = lines(
        &fixture,
        "SELECT CAST(v AS TEXT) FROM (SELECT t AS v FROM a INTERSECT SELECT z FROM b) q \
         ORDER BY v",
    );
    let only_local = lines(&fixture, "SELECT t FROM a EXCEPT SELECT z FROM b");
    let only_date = lines(
        &fixture,
        "SELECT CAST(v AS TEXT) FROM (SELECT d AS v FROM a EXCEPT SELECT z FROM b) q",
    );

    // Assert
    assert_eq!(common, [FIRST, SECOND, "NULL"]);
    assert!(only_local.is_empty(), "{only_local:?}");
    assert_eq!(only_date, [THIRD]);
}

#[test]
fn should_unite_every_input_of_a_chain_in_one_type() {
    // Arrange
    let fixture = tables("issue-2167-chain");

    // Act
    let rows = lines(
        &fixture,
        "SELECT CAST(v AS TEXT), n FROM (SELECT d AS v, 1 AS n FROM a \
         UNION ALL SELECT t, 2 FROM b UNION ALL SELECT z, 3 FROM b) q ORDER BY n, v",
    );

    // Assert
    assert_eq!(
        rows,
        [
            format!("{FIRST}|1"),
            format!("{THIRD}|1"),
            "NULL|1".to_string(),
            format!("{SECOND}|2"),
            format!("{THIRD}|2"),
            "NULL|2".to_string(),
            format!("{FIRST}|3"),
            format!("{SECOND}|3"),
            "NULL|3".to_string(),
        ]
    );
}

#[test]
fn should_unite_the_columns_of_a_star_in_one_type() {
    // Arrange
    let fixture = tables("issue-2167-star");

    // Act
    let rows = lines(
        &fixture,
        "SELECT CAST(t AS TEXT), CAST(z AS TEXT) FROM \
         (SELECT * FROM a WHERE id = 1 UNION SELECT id, z, t, d FROM b WHERE id = 1) q \
         ORDER BY z",
    );

    // Assert
    assert_eq!(
        rows,
        [
            format!("{SECOND}|{SECOND}"),
            format!("{SECOND}|2026-01-02 04:04:05+01"),
        ]
    );
}

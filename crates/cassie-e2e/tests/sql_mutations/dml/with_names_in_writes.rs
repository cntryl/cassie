//! The names of a statement's `WITH` list in data-modifying `WITH` bodies,
//! `ON CONFLICT` and `MERGE`. A name that cannot be read refuses the statement
//! instead of reading a table of the same name (#2122).

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 8] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE log (id INT)",
    "CREATE SEQUENCE q",
    "INSERT INTO held VALUES (1, 10), (2, 20)",
    "INSERT INTO src VALUES (1, 100), (2, 200)",
    "INSERT INTO s VALUES (1, -1), (2, -2)",
];

/// Statements, a query over their effect and the rows PostgreSQL returns.
type Case = (&'static str, &'static str, &'static [&'static [i64]]);

const HELD: &str = "SELECT id, v FROM held ORDER BY id";

const NESTED_WRITES: [Case; 11] = [
    (
        "WITH s AS (SELECT id, v FROM src), u AS (UPDATE held SET v = s.v FROM s \
         WHERE s.id = held.id RETURNING held.id) SELECT * FROM u",
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT v FROM s WHERE s.id = 1)",
        HELD,
        &[&[1, 100], &[2, 20]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = 5 WHERE EXISTS (SELECT 1 FROM s WHERE s.v = 200)",
        HELD,
        &[&[1, 5], &[2, 20]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) MERGE INTO held USING (SELECT 2 AS id) x \
         ON x.id = held.id WHEN MATCHED THEN UPDATE SET v = (SELECT v FROM s WHERE s.id = 2)",
        HELD,
        &[&[1, 10], &[2, 200]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) MERGE INTO held USING (SELECT 2 AS id) x \
         ON x.id = held.id AND EXISTS (SELECT 1 FROM s WHERE s.v = 100) \
         WHEN MATCHED AND (SELECT max(v) FROM s) = 200 THEN DELETE",
        HELD,
        &[&[1, 10]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) MERGE INTO held USING (SELECT 3 AS id) x \
         ON x.id = held.id WHEN NOT MATCHED THEN INSERT VALUES (x.id, (SELECT max(v) FROM s))",
        HELD,
        &[&[1, 10], &[2, 20], &[3, 200]],
    ),
    (
        "WITH s AS (SELECT id FROM src WHERE v = 100), \
         d AS (DELETE FROM held WHERE id IN (SELECT id FROM s) RETURNING id) SELECT * FROM d",
        HELD,
        &[&[2, 20]],
    ),
    (
        "WITH s AS (SELECT id + 50 AS id, v FROM src), \
         i AS (INSERT INTO held SELECT id, v FROM s RETURNING id) SELECT * FROM i",
        HELD,
        &[&[1, 10], &[2, 20], &[51, 100], &[52, 200]],
    ),
    (
        "WITH a AS (SELECT 1 AS v), s AS (SELECT v + 1 AS v FROM a), \
         u AS (UPDATE held SET v = (SELECT v FROM s) WHERE id = 1 RETURNING v) SELECT * FROM u",
        HELD,
        &[&[1, 2], &[2, 20]],
    ),
    // A later name is not in scope without `RECURSIVE`, so this is the table.
    (
        "WITH u AS (UPDATE held SET v = (SELECT max(v) FROM s) WHERE id = 1 RETURNING v), \
         s AS (SELECT 5 AS v) SELECT * FROM u",
        HELD,
        &[&[1, -1], &[2, 20]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) UPDATE held \
         SET v = (SELECT v FROM s WHERE s.id = held.id)",
        HELD,
        &[&[1, 100], &[2, 200]],
    ),
];

/// Statements that name a `WITH` query where it cannot be read, and that
/// query's name.
const REFUSED: [(&str, &str); 8] = [
    (
        "WITH s AS (INSERT INTO log VALUES (7) RETURNING id), \
         b AS (INSERT INTO log SELECT id + 1 FROM s RETURNING id) SELECT * FROM b",
        "s",
    ),
    (
        "WITH s AS (INSERT INTO log VALUES (7) RETURNING id) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT max(id) FROM s)",
        "s",
    ),
    (
        "WITH s AS (INSERT INTO log VALUES (7) RETURNING id) MERGE INTO held \
         USING (SELECT 1 AS id) x ON x.id = held.id \
         WHEN MATCHED THEN UPDATE SET v = (SELECT max(id) FROM s)",
        "s",
    ),
    (
        "WITH RECURSIVE u AS (UPDATE held SET v = (SELECT max(v) FROM s) WHERE id = 2 \
         RETURNING v), s AS (SELECT 5 AS v) SELECT * FROM u",
        "s",
    ),
    (
        "WITH s AS (SELECT nextval('q') AS v), \
         u AS (UPDATE held SET v = (SELECT v FROM s) WHERE id = 1 RETURNING v) \
         SELECT u.v, s.v FROM u, s",
        "s",
    ),
    (
        "WITH s AS (SELECT nextval('q') AS v) MERGE INTO held USING (SELECT 1 AS id) x \
         ON x.id = held.id AND EXISTS (SELECT 1 FROM s) \
         WHEN MATCHED THEN UPDATE SET v = (SELECT v FROM s)",
        "s",
    ),
    // One reader in a place that may run for each row would call it again.
    (
        "WITH s AS (SELECT nextval('q') AS v) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT v FROM s)",
        "s",
    ),
    // PostgreSQL refuses a data-modifying query below the top level.
    (
        "WITH u AS (WITH d AS (DELETE FROM held WHERE id = 1 RETURNING id) \
         INSERT INTO log VALUES (8) RETURNING id) SELECT * FROM u",
        "d",
    ),
];

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(label, &SETUP)
}

fn ints(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().map(|value| Value::Int64(*value)).collect())
        .collect()
}

#[test]
fn should_read_with_queries_in_nested_writes() {
    // Arrange
    let expected = NESTED_WRITES
        .map(|(sql, _, rows)| (sql, Ok::<_, String>(ints(rows))))
        .to_vec();

    // Act
    let actual = NESTED_WRITES
        .map(|(sql, check, _)| {
            let fixture = fixture("with-names-nested-writes");
            let result = fixture
                .execute(sql)
                .map(|_| fixture.rows(check))
                .map_err(|error| error.to_string());
            (sql, result)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_refuse_a_write_that_cannot_read_a_with_query() {
    // Arrange
    let untouched = (ints(&[&[1, 10], &[2, 20]]), ints(&[&[0]]), ints(&[&[1]]));
    let expected = REFUSED
        .map(|(sql, _)| (sql, "0A000", true, untouched.clone()))
        .to_vec();

    // Act
    let actual = REFUSED
        .map(|(sql, name)| {
            let fixture = fixture("with-names-refused");
            let error = fixture.error(sql);
            let named = error
                .to_string()
                .contains(&format!("WITH query \"{name}\""));
            let state = (
                fixture.rows(HELD),
                fixture.rows("SELECT count(*) FROM log"),
                fixture.rows("SELECT nextval('q')"),
            );
            (sql, error.sql_state(), named, state)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[path = "with_names_in_writes_scopes.rs"]
mod scopes;

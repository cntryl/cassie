//! A `relation.*` in the derived table that a write reads stands for the
//! columns of that relation, as it does in a `SELECT` (#2460). The expected
//! values are those of PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// `gi` declares an `id`, `g` does not, and the columns of `qc` need quotes.
const SETUP: [&str; 8] = [
    "CREATE TABLE held (id INT PRIMARY KEY, n TEXT)",
    "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, n INT)",
    "CREATE TABLE g (x TEXT, y INT)",
    "CREATE TABLE copied (c1 INT, c2 TEXT, c3 INT, c4 INT, c5 TEXT, c6 INT)",
    "INSERT INTO gi VALUES (1, 'a', 10), (2, 'b', 20)",
    "INSERT INTO g VALUES ('a', 1), ('b', 3)",
    "CREATE TABLE qc (\"My Col\" TEXT, \"Num\" INT, num INT)",
    "INSERT INTO qc VALUES ('q', 1, 3)",
];

const RESET: [&str; 3] = [
    "DELETE FROM held",
    "DELETE FROM copied",
    "INSERT INTO held VALUES (1, 'a'), (2, 'b'), (3, 'c')",
];

/// Writes that read a derived table with a `relation.*`, with the rows of
/// `held` that they leave.
const DELETES: [(&str, &str); 7] = [
    (
        "DELETE FROM held USING (SELECT gi.*, 'zz' AS f FROM gi) a WHERE held.n = a.f",
        "1|a,2|b,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, 3 AS f FROM gi) a WHERE held.id = a.f",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, 'zz' AS f FROM gi) a WHERE held.n = a.x",
        "3|c",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, 'c' AS f FROM g) a WHERE held.n = a.f",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, 2 AS f FROM g) a WHERE held.id = a.y",
        "2|b",
    ),
    (
        "DELETE FROM held USING (SELECT gi.x, gi.* FROM gi) a \
         WHERE held.id = a.id AND a.n = 20",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, row_number() OVER (ORDER BY gi.id) AS rn \
         FROM gi) a WHERE held.id = a.rn AND a.rn > 1",
        "1|a,3|c",
    ),
];

const UPDATES: [(&str, &str); 10] = [
    (
        "UPDATE held SET n = a.f FROM (SELECT gi.*, 'new' AS f FROM gi) a WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
    (
        "UPDATE held SET n = a.f FROM (SELECT gi.*, 'new' AS f FROM gi WHERE id = 1) a \
         WHERE held.id = 1",
        "1|new,2|b,3|c",
    ),
    (
        "UPDATE held SET n = a.f || a.y FROM (SELECT q.*, 'new' AS f FROM g q) a \
         WHERE held.id = a.y",
        "1|new1,2|b,3|new3",
    ),
    (
        "UPDATE held SET n = a.f FROM (SELECT z.* FROM (SELECT g.*, 'new' AS f FROM g) z) a \
         WHERE held.id = a.y",
        "1|new,2|b,3|new",
    ),
    (
        "UPDATE held SET n = a.f FROM (SELECT * FROM (SELECT gi.*, 'new' AS f FROM gi) z) a \
         WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
    (
        "UPDATE held SET n = a.b || a.c FROM (SELECT q.*, 1 AS f FROM gi q(a, b, c)) a \
         WHERE held.id = a.a",
        "1|a10,2|b20,3|c",
    ),
    (
        "UPDATE held SET n = a.f || a.y || a.id \
         FROM (SELECT g.*, gi.*, 'new' AS f FROM g JOIN gi ON gi.x = g.x) a \
         WHERE held.id = a.y",
        "1|new11,2|b,3|new32",
    ),
    (
        "UPDATE held SET n = a.r || a.f FROM (SELECT g.*, 'new' AS f FROM g) a(q, r, f) \
         WHERE held.id = a.r",
        "1|1new,2|b,3|3new",
    ),
    (
        "UPDATE held SET n = a.\"My Col\" || a.num FROM (SELECT qc.*, 'new' AS f FROM qc) a \
         WHERE held.id = a.\"Num\"",
        "1|q3,2|b,3|c",
    ),
    (
        "WITH a AS (SELECT gi.*, 'new' AS f FROM gi) \
         UPDATE held SET n = a.f FROM a WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
];

const MERGES: [(&str, &str); 2] = [
    (
        "MERGE INTO held USING (SELECT gi.*, 'new' AS f FROM gi) a ON held.id = a.id \
         WHEN MATCHED THEN UPDATE SET n = a.f",
        "1|new,2|new,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT g.*, 'new' AS f FROM g) a ON held.id = a.y + 1 \
         WHEN MATCHED THEN DELETE \
         WHEN NOT MATCHED THEN INSERT VALUES (a.y + 6, a.f)",
        "1|a,3|c,9|new",
    ),
];

const LATERALS: [(&str, &str); 1] = [(
    "UPDATE held SET n = b.f FROM gi a, \
     LATERAL (SELECT g.*, 'new' || a.n AS f FROM g WHERE g.x = a.x) b WHERE held.id = b.y",
    "1|new10,2|b,3|new20",
)];

/// Writes whose source repeats a column name, with what `RETURNING` hands to
/// the `INSERT`.
const REPEATED: [(&str, &str); 5] = [
    (
        "WITH d AS (UPDATE held SET n = 'new' \
         FROM (SELECT gi.*, h.id, h.x FROM gi JOIN gi h ON gi.id < h.id) s(p, q, r, o, m) \
         WHERE held.id = s.p RETURNING s.*) \
         INSERT INTO copied (c1, c2, c3, c4, c5) SELECT * FROM d",
        "1|a|10|2|b|NULL",
    ),
    (
        "WITH d AS (UPDATE held SET n = 'new' \
         FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
         WHERE held.id = 1 RETURNING s.*) INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
    (
        "WITH d AS (DELETE FROM held \
         USING (SELECT gi.n, h.n, h.x FROM gi JOIN gi h ON gi.id < h.id) s \
         WHERE held.n = 'c' RETURNING *) \
         INSERT INTO copied (c1, c2, c3, c4, c5) SELECT * FROM d",
        "3|c|10|20|b|NULL",
    ),
    (
        "WITH s AS (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id), \
         d AS (DELETE FROM held USING s WHERE held.n = 'c' RETURNING s.*) \
         INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
    (
        "WITH d AS (MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
         ON held.id = 1 WHEN MATCHED THEN UPDATE SET n = 'new' RETURNING s.*) \
         INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
];

/// Writes that read the declared `id` of a join through a column list, or by its
/// name, beside the hidden row identity of `g` (#2483).
const DECLARED_IDS: [(&str, &str); 12] = [
    (
        "UPDATE held SET n = a.p FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = 3 AND a.r = 2",
        "1|a,2|b,3|b",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) ON held.id = a.r WHEN MATCHED THEN UPDATE SET n = 'new'",
        "1|new,2|new,3|c",
    ),
    (
        "WITH c AS (SELECT * FROM g JOIN gi USING (x)) UPDATE held SET n = 'new' FROM c a(p, q, r, s) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "INSERT INTO held SELECT a.r + 7, a.p FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s)",
        "1|a,2|b,3|c,8|a,9|b",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM gi JOIN g USING (x)) a(p, q, r, s) WHERE held.id = a.q",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM gi JOIN g USING (x)) a(p, q, r, s) WHERE held.id = a.q",
        "3|c",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN gi ON gi.x = g.x) a(p, q, r, s, t) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM gi JOIN g ON gi.x = g.x) a(p, q, r, s, t) WHERE held.id = a.p",
        "3|c",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN gi ON gi.x = g.x) a WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM gi JOIN g ON gi.x = g.x) a WHERE held.id = a.id",
        "3|c",
    ),
];

/// Writes from a derived table with `t.*` and from a listed `USING` join (#2414).
const REPORTED: [(&str, &str); 6] = [
    (
        "UPDATE held SET n = 'new' FROM (SELECT t.* FROM g t) s WHERE held.n = s.x",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT t.* FROM g t) s WHERE held.id = s.y",
        "2|b",
    ),
    (
        "MERGE INTO held USING (SELECT t.* FROM g t) s ON held.id = s.y WHEN MATCHED THEN UPDATE SET n = s.x || '!'",
        "1|a!,2|b,3|b!",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN g k USING (x)) s(x, c1, c2) WHERE held.n = s.x AND s.c1 = 3",
        "1|a,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN g k USING (x)) s(x, c1, c2) WHERE held.id = s.c2",
        "2|b",
    ),
    (
        "MERGE INTO held USING (SELECT * FROM g JOIN g k USING (x)) s(x, c1, c2) ON held.n = s.x WHEN MATCHED AND s.c1 = 3 THEN DELETE",
        "1|a,3|c",
    ),
];

/// Writes that name a column which their source has twice.
const AMBIGUOUS: [&str; 5] = [
    "UPDATE held SET n = s.x FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s",
    "UPDATE held SET n = 'v' FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
     WHERE x = 'a'",
    "DELETE FROM held USING (SELECT gi.x, h.x FROM gi JOIN gi h ON gi.id < h.id) s \
     WHERE s.x = 'b'",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s RETURNING s.x",
    "MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
     ON held.id = s.id WHEN MATCHED THEN DELETE",
];

fn text(rows: &[Vec<Value>]) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => panic!("unexpected cell {other:?}"),
    };
    rows.iter()
        .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
        .collect::<Vec<_>>()
        .join(",")
}

/// What `read` finds after `write`, or the error of the write.
fn outcome(fixture: &SqlFixture, write: &str, read: &str) -> String {
    for statement in RESET {
        fixture.execute(statement).expect(statement);
    }
    match fixture.execute(write) {
        Ok(_) => text(&fixture.rows(read)),
        Err(error) => error.to_string(),
    }
}

fn outcomes<'sql>(
    label: &str,
    read: &str,
    writes: &[(&'sql str, &str)],
) -> Vec<(&'sql str, String)> {
    let fixture = sql_fixture(label, &SETUP);
    writes
        .iter()
        .map(|(write, _)| (*write, outcome(&fixture, write, read)))
        .collect()
}

fn expected<'sql>(writes: &[(&'sql str, &str)]) -> Vec<(&'sql str, String)> {
    writes
        .iter()
        .map(|(write, rows)| (*write, (*rows).to_owned()))
        .collect()
}

const HELD: &str = "SELECT id, n FROM held ORDER BY id";

#[test]
fn should_delete_the_rows_that_match_a_starred_derived_table() {
    // Arrange
    let expected = expected(&DELETES);

    // Act
    let found = outcomes("starred-source-delete", HELD, &DELETES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_store_the_named_column_of_a_starred_derived_table() {
    // Arrange
    let expected = expected(&UPDATES);

    // Act
    let found = outcomes("starred-source-update", HELD, &UPDATES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_merge_the_named_column_of_a_starred_derived_table() {
    // Arrange
    let expected = expected(&MERGES);

    // Act
    let found = outcomes("starred-source-merge", HELD, &MERGES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_starred_lateral_table() {
    // Arrange
    let expected = expected(&LATERALS);

    // Act
    let found = outcomes("starred-source-lateral", HELD, &LATERALS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_by_the_declared_id_of_a_join() {
    // Arrange
    let expected = expected(&DECLARED_IDS);

    // Act
    let found = outcomes("starred-source-declared-id", HELD, &DECLARED_IDS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_starred_source_with_every_statement() {
    // Arrange
    let expected = expected(&REPORTED);

    // Act
    let found = outcomes("starred-source-reported", HELD, &REPORTED);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_return_each_column_of_a_source_that_repeats_a_name() {
    // Arrange
    let expected = expected(&REPEATED);

    // Act
    let found = outcomes(
        "starred-source-returning",
        "SELECT * FROM (SELECT c1, c2, c3, c4, c5, c6 FROM copied) c",
        &REPEATED,
    );

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_refuse_a_name_that_the_source_has_twice() {
    // Arrange
    let fixture = sql_fixture("starred-source-ambiguous", &SETUP);
    let expected = AMBIGUOUS.map(|write| (write, true, "1|a,2|b,3|c".to_owned()));

    // Act
    let found = AMBIGUOUS.map(|write| {
        for statement in RESET {
            fixture.execute(statement).expect(statement);
        }
        let ambiguous = fixture
            .execute(write)
            .is_err_and(|error| error.to_string().contains("ambiguous"));
        (write, ambiguous, text(&fixture.rows(HELD)))
    });

    // Assert
    assert_eq!(found, expected);
}

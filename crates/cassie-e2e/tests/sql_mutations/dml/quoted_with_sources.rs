//! A write that reads a `WITH` query finds its columns by the names that need
//! quotes, and tells names apart that differ only in case (#2343). The expected
//! values are those of PostgreSQL 18.6.

use super::starred_sources::text;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// `qi` declares an `id`, `qc` does not.
const SETUP: [&str; 6] = [
    "CREATE TABLE held (id INT PRIMARY KEY, n TEXT)",
    r#"CREATE TABLE qi (id INT PRIMARY KEY, "Num" INT, num INT, "My Col" TEXT)"#,
    "INSERT INTO qi VALUES (7, 1, 3, 'q')",
    r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT)"#,
    "INSERT INTO qc VALUES ('q', 1, 3)",
    r#"CREATE VIEW qv AS SELECT "Num", num, "My Col" FROM qi"#,
];

const RESET: [&str; 2] = [
    "DELETE FROM held",
    "INSERT INTO held VALUES (1, 'a'), (2, 'b'), (3, 'c')",
];

/// Each kind of `WITH` query whose columns need quotes, with the rows of `held`
/// that a write by `"Num"` leaves.
const SOURCES: [(&str, &str); 12] = [
    (
        r#"WITH s AS (SELECT "Num" FROM qi) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT num, "Num" FROM qi) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT * FROM qi) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT p.* FROM qc p(c0)) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s("Num", num) AS (SELECT 1, 3) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) DELETE FROM held USING s x WHERE held.id = x."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT 1 AS k, 3 AS num) DELETE FROM held USING s x("Num") WHERE held.id = x."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (UPDATE qi SET num = 3 RETURNING "Num", num) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH RECURSIVE s("Num", num) AS (SELECT 0, 3 UNION ALL SELECT "Num" + 1, num FROM s WHERE "Num" < 1) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH r AS (SELECT "Num", num FROM qi), s AS (SELECT * FROM r) DELETE FROM held USING s WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) DELETE FROM held USING s JOIN qc ON qc."Num" = s."Num" WHERE held.id = s."Num""#,
        "2|b,3|c",
    ),
];

/// Each clause of a write that reads such a query.
const CLAUSES: [(&str, &str); 10] = [
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) DELETE FROM held USING s WHERE held.id = s.num"#,
        "1|a,2|b",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) DELETE FROM held USING s WHERE held.id = "Num""#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) DELETE FROM held USING s WHERE held.id = 2 AND s."My Col" = 'q'"#,
        "1|a,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) DELETE FROM held USING s WHERE held.id IN (SELECT s."Num")"#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) UPDATE held SET n = 'x' FROM s WHERE held.id = s."Num""#,
        "1|x,2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) UPDATE held SET id = s."Num" + 8, n = s."My Col" FROM s WHERE held.id = 2"#,
        "1|a,3|c,9|q",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) UPDATE held SET (id, n) = (SELECT s."Num" + 8, s."My Col") FROM s WHERE held.id = 2"#,
        "1|a,3|c,9|q",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) MERGE INTO held USING s ON held.id = s."Num" WHEN MATCHED THEN DELETE"#,
        "2|b,3|c",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) MERGE INTO held USING s ON held.id = s.num WHEN MATCHED AND s."Num" = 1 THEN UPDATE SET id = s."Num" + 8, n = s."My Col""#,
        "1|a,2|b,9|q",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) MERGE INTO held USING s ON held.id = s."Num" + 8 WHEN NOT MATCHED AND s."Num" = 1 THEN INSERT VALUES (s."Num" + 8, s."My Col")"#,
        "1|a,2|b,3|c,9|q",
    ),
];

/// What `RETURNING` hands back of such a query.
const RETURNED: [(&str, &str); 5] = [
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) DELETE FROM held USING s WHERE held.id = 2 RETURNING held.id, s."Num", s.num, s."My Col""#,
        "2|1|3|q",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) DELETE FROM held USING s WHERE held.id = 2 RETURNING s.*"#,
        "1|3|q",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) UPDATE held SET n = 'x' FROM s WHERE held.id = 2 RETURNING s."Num", num"#,
        "1|3",
    ),
    (
        r#"WITH s AS (SELECT "Num", num, "My Col" FROM qi) UPDATE held SET n = 'x' FROM s WHERE held.id = 2 RETURNING *"#,
        "2|x|1|3|q",
    ),
    (
        r#"WITH s AS (SELECT "Num", num FROM qi) MERGE INTO held USING s ON held.id = s."Num" WHEN MATCHED THEN DELETE RETURNING held.id, s."Num", s.num"#,
        "1|1|3",
    ),
];

/// Direct derived-table, `VALUES`, and view sources in `DELETE`, `UPDATE`, and
/// matched `MERGE` actions, including their source reads and returned columns.
const DIRECT_RETURNED: [(&str, &str); 9] = [
    (
        r#"DELETE FROM held USING (SELECT "Num", num, "My Col" FROM qi) s WHERE held.id = s."Num" AND s.num = 3 RETURNING s."Num", s.num, s."My Col""#,
        "1|3|q",
    ),
    (
        r#"DELETE FROM held USING (VALUES (1, 3, 'q')) AS s("Num", num, "My Col") WHERE held.id = s."Num" AND s.num = 3 RETURNING s."Num", s.num, s."My Col""#,
        "1|3|q",
    ),
    (
        r#"DELETE FROM held USING qv AS s WHERE held.id = s."Num" AND s.num = 3 RETURNING s."Num", s.num, s."My Col""#,
        "1|3|q",
    ),
    (
        r#"UPDATE held SET id = s."Num" + 8, n = s."My Col" FROM (SELECT "Num", num, "My Col" FROM qi) s WHERE held.id = 2 AND s."Num" = 1 AND s.num = 3 RETURNING held.id, s."Num", s.num, s."My Col""#,
        "9|1|3|q",
    ),
    (
        r#"UPDATE held SET id = s."Num" + 8, n = s."My Col" FROM (VALUES (1, 3, 'q')) AS s("Num", num, "My Col") WHERE held.id = 2 AND s."Num" = 1 AND s.num = 3 RETURNING held.id, s."Num", s.num, s."My Col""#,
        "9|1|3|q",
    ),
    (
        r#"UPDATE held SET id = s."Num" + 8, n = s."My Col" FROM qv AS s WHERE held.id = 2 AND s."Num" = 1 AND s.num = 3 RETURNING held.id, s."Num", s.num, s."My Col""#,
        "9|1|3|q",
    ),
    (
        r#"MERGE INTO held USING (SELECT "Num", num, "My Col" FROM qi) s ON held.id = s."Num" AND s.num = 3 WHEN MATCHED AND s."Num" = 1 THEN UPDATE SET id = s."Num" + 8, n = s."My Col" RETURNING held.id, s."Num", s.num, s."My Col""#,
        "9|1|3|q",
    ),
    (
        r#"MERGE INTO held USING (VALUES (1, 3, 'q')) AS s("Num", num, "My Col") ON held.id = s."Num" AND s.num = 3 WHEN MATCHED AND s."Num" = 1 THEN UPDATE SET id = s."Num" + 8, n = s."My Col" RETURNING held.id, s."Num", s.num, s."My Col""#,
        "9|1|3|q",
    ),
    (
        r#"MERGE INTO held USING qv AS s ON held.id = s."Num" AND s.num = 3 WHEN MATCHED AND s."Num" = 1 THEN UPDATE SET id = s."Num" + 8, n = s."My Col" RETURNING held.id, s."Num", s.num, s."My Col""#,
        "9|1|3|q",
    ),
];

/// Direct derived-table, `VALUES`, and view sources inserted by an unmatched
/// `MERGE` action.
const DIRECT_MERGE_INSERTS: [(&str, &str); 3] = [
    (
        r#"MERGE INTO held USING (SELECT "Num", num FROM qi) AS s ON held.id = s."Num" + 8 WHEN NOT MATCHED AND s."Num" = 1 AND s.num = 3 THEN INSERT VALUES (s."Num" + 8, s.num::text)"#,
        "1|a,2|b,3|c,9|3",
    ),
    (
        r#"MERGE INTO held USING (VALUES (1, 3)) AS s("Num", num) ON held.id = s."Num" + 8 WHEN NOT MATCHED AND s."Num" = 1 AND s.num = 3 THEN INSERT VALUES (s."Num" + 8, s.num::text)"#,
        "1|a,2|b,3|c,9|3",
    ),
    (
        r#"MERGE INTO held USING qv AS s ON held.id = s."Num" + 8 WHEN NOT MATCHED AND s."Num" = 1 AND s.num = 3 THEN INSERT VALUES (s."Num" + 8, s.num::text)"#,
        "1|a,2|b,3|c,9|3",
    ),
];

fn held(fixture: &SqlFixture) -> String {
    text(&fixture.rows("SELECT id, n FROM held ORDER BY id"))
}

/// What `read` finds of each write, or the error of the write.
fn outcomes<'sql>(
    label: &str,
    writes: &[(&'sql str, &str)],
    read: impl Fn(&SqlFixture, &str) -> Result<String, String>,
) -> Vec<(&'sql str, String)> {
    let fixture = sql_fixture(label, &SETUP);
    let outcome = |(write, _): &(&'sql str, &str)| {
        for statement in RESET {
            fixture.execute(statement).expect(statement);
        }
        let found = read(&fixture, write).unwrap_or_else(|error| error);
        (*write, found)
    };
    writes.iter().map(outcome).collect()
}

/// The rows of `held` after `write`.
fn left(fixture: &SqlFixture, write: &str) -> Result<String, String> {
    fixture
        .execute(write)
        .map(|_| held(fixture))
        .map_err(|error| error.to_string())
}

/// The rows that `write` returns.
fn returned(fixture: &SqlFixture, write: &str) -> Result<String, String> {
    fixture
        .execute(write)
        .map(|result| text(result.rows()))
        .map_err(|error| error.to_string())
}

fn expected<'sql>(writes: &[(&'sql str, &str)]) -> Vec<(&'sql str, String)> {
    writes
        .iter()
        .map(|(write, rows)| (*write, (*rows).to_owned()))
        .collect()
}

#[test]
fn should_write_by_a_quoted_column_of_each_with_query() {
    // Arrange
    let expected = expected(&SOURCES);

    // Act
    let found = outcomes("quoted-with-sources", &SOURCES, left);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_read_a_quoted_column_of_a_with_query_in_each_clause() {
    // Arrange
    let expected = expected(&CLAUSES);

    // Act
    let found = outcomes("quoted-with-clauses", &CLAUSES, left);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_return_the_quoted_columns_of_a_with_query() {
    // Arrange
    let expected = expected(&RETURNED);

    // Act
    let found = outcomes("quoted-with-returned", &RETURNED, returned);

    // Assert
    assert_eq!(found, expected);
}

/// Refs #2343.
#[test]
fn should_return_case_distinct_columns_from_each_direct_dml_source() {
    // Arrange
    let expected = expected(&DIRECT_RETURNED);

    // Act
    let found = outcomes("quoted-direct-dml-sources", &DIRECT_RETURNED, returned);

    // Assert
    assert_eq!(found, expected);
}

/// Refs #2343.
#[test]
fn should_insert_by_case_distinct_columns_from_direct_merge_sources() {
    // Arrange
    let expected = expected(&DIRECT_MERGE_INSERTS);

    // Act
    let found = outcomes("quoted-direct-merge-inserts", &DIRECT_MERGE_INSERTS, left);

    // Assert
    assert_eq!(found, expected);
}

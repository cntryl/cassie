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
const REFUSED: [(&str, &str); 2] = [
    (
        "WITH RECURSIVE u AS (UPDATE held SET v = (SELECT max(v) FROM s) WHERE id = 2 \
         RETURNING v), s AS (SELECT 5 AS v) SELECT * FROM u",
        "s",
    ),
    // PostgreSQL refuses a data-modifying query below the top level.
    (
        "WITH u AS (WITH d AS (DELETE FROM held WHERE id = 1 RETURNING id) \
         INSERT INTO log VALUES (8) RETURNING id) SELECT * FROM u",
        "d",
    ),
];

/// A statement whose later parts read one of its `WITH` queries, with the rows
/// PostgreSQL leaves in `held` and `log` and the next number of the sequence.
type LaterRead = (
    &'static str,
    &'static [&'static [i64]],
    &'static [&'static [i64]],
    i64,
);

const READ_BY_LATER_PARTS: [LaterRead; 6] = [
    (
        "WITH s AS (INSERT INTO log VALUES (7) RETURNING id), \
         b AS (INSERT INTO log SELECT id + 1 FROM s RETURNING id) SELECT * FROM b",
        &[&[1, 10], &[2, 20]],
        &[&[7], &[8]],
        1,
    ),
    (
        "WITH s AS (INSERT INTO log VALUES (7) RETURNING id) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT max(id) FROM s)",
        &[&[1, 7], &[2, 20]],
        &[&[7]],
        1,
    ),
    (
        "WITH s AS (INSERT INTO log VALUES (7) RETURNING id) MERGE INTO held \
         USING (SELECT 1 AS id) x ON x.id = held.id \
         WHEN MATCHED THEN UPDATE SET v = (SELECT max(id) FROM s)",
        &[&[1, 7], &[2, 20]],
        &[&[7]],
        1,
    ),
    (
        "WITH s AS (SELECT nextval('q') AS v), \
         u AS (UPDATE held SET v = (SELECT v FROM s) WHERE id = 1 RETURNING v) \
         SELECT u.v, s.v FROM u, s",
        &[&[1, 1], &[2, 20]],
        &[],
        2,
    ),
    (
        "WITH s AS (SELECT nextval('q') AS v) MERGE INTO held USING (SELECT 1 AS id) x \
         ON x.id = held.id AND EXISTS (SELECT 1 FROM s) \
         WHEN MATCHED THEN UPDATE SET v = (SELECT v FROM s)",
        &[&[1, 1], &[2, 20]],
        &[],
        2,
    ),
    (
        "WITH s AS (SELECT nextval('q') AS v) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT v FROM s)",
        &[&[1, 1], &[2, 20]],
        &[],
        2,
    ),
];

/// Statements with a `WITH` list inside a data-changing `WITH` query, the rows
/// PostgreSQL returns and those it leaves in `held`.
type InnerCase = (
    &'static str,
    &'static [&'static [i64]],
    &'static [&'static [i64]],
);

const INNER_LISTS: [InnerCase; 8] = [
    (
        "WITH u AS (WITH x AS (SELECT * FROM src) UPDATE held SET v = x.v + 5 FROM x \
         WHERE x.id = held.id RETURNING held.id) SELECT count(*) FROM u",
        &[&[2]],
        &[&[1, 105], &[2, 205]],
    ),
    (
        "WITH u AS (WITH x AS (SELECT * FROM src WHERE id = 2) DELETE FROM held USING x \
         WHERE x.id = held.id RETURNING held.id) SELECT * FROM u",
        &[&[2]],
        &[&[1, 10]],
    ),
    (
        "WITH u AS (WITH x (k, w) AS (SELECT * FROM src) UPDATE held SET v = x.w FROM x \
         WHERE x.k = held.id RETURNING *) SELECT k + w FROM u ORDER BY k",
        &[&[101], &[202]],
        &[&[1, 100], &[2, 200]],
    ),
    // The inner name hides the table `s`.
    (
        "WITH u AS (WITH s AS (SELECT * FROM src) UPDATE held SET v = s.v FROM s \
         WHERE s.id = held.id RETURNING s.v) SELECT v FROM u ORDER BY v",
        &[&[100], &[200]],
        &[&[1, 100], &[2, 200]],
    ),
    // The inner name hides an outer one of other column types.
    (
        "WITH x AS (SELECT 'no' AS id, 'no' AS v), u AS (WITH x AS (SELECT * FROM src) \
         UPDATE held SET v = x.v FROM x WHERE x.id = held.id RETURNING x.v) \
         SELECT v + 1 AS w FROM u ORDER BY w",
        &[&[101], &[201]],
        &[&[1, 100], &[2, 200]],
    ),
    (
        "WITH u AS (WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r \
         WHERE n < 2) UPDATE held SET v = r.n FROM r WHERE r.n = held.id RETURNING r.n) \
         SELECT n FROM u ORDER BY n",
        &[&[1], &[2]],
        &[&[1, 1], &[2, 2]],
    ),
    (
        "WITH u AS (WITH x AS (SELECT * FROM src), y AS (SELECT id AS k, v + 1 AS w FROM x) \
         UPDATE held SET v = y.w FROM y WHERE y.k = held.id RETURNING y.*) \
         SELECT w FROM u ORDER BY w",
        &[&[101], &[201]],
        &[&[1, 101], &[2, 201]],
    ),
    (
        "WITH a AS (SELECT * FROM src WHERE id = 2), u AS (WITH x AS (SELECT * FROM a) \
         UPDATE held SET v = x.v FROM x WHERE x.id = held.id RETURNING x.v) SELECT * FROM u",
        &[&[200]],
        &[&[1, 10], &[2, 200]],
    ),
];

/// An inner `WITH` query with a volatile function and two readers, which runs
/// once.
const VOLATILE_INNER: [&str; 2] = [
    "WITH u AS (WITH x AS (SELECT nextval('q') AS n) UPDATE held SET v = (SELECT n FROM x) \
     WHERE id = 1 RETURNING (SELECT n FROM x)) SELECT * FROM u",
    "WITH u AS (WITH x AS (SELECT nextval('q') AS n) UPDATE held SET v = x.n FROM x \
     WHERE held.id = 1 RETURNING (SELECT n FROM x)) SELECT * FROM u",
];

/// `MERGE` statements over a data-changing `WITH` query, and the rows
/// PostgreSQL leaves in `held`, `src` and `log`.
type MergeCase = (
    &'static str,
    &'static [&'static [i64]],
    &'static [&'static [i64]],
    &'static [&'static [i64]],
);

const MERGES: [MergeCase; 5] = [
    (
        "WITH d AS (DELETE FROM src WHERE id = 2 RETURNING id, v) MERGE INTO held USING d \
         ON d.id = held.id WHEN MATCHED THEN UPDATE SET v = d.v",
        &[&[1, 10], &[2, 200]],
        &[&[1, 100]],
        &[],
    ),
    (
        "WITH d AS (DELETE FROM src RETURNING id + 1 AS id, v) MERGE INTO held USING d \
         ON d.id = held.id WHEN MATCHED THEN UPDATE SET v = d.v \
         WHEN NOT MATCHED THEN INSERT VALUES (d.id, d.v)",
        &[&[1, 10], &[2, 100], &[3, 200]],
        &[],
        &[],
    ),
    // A query that nothing reads runs too.
    (
        "WITH d AS (INSERT INTO log VALUES (7) RETURNING id) MERGE INTO held USING src \
         ON src.id = held.id WHEN MATCHED THEN UPDATE SET v = src.v",
        &[&[1, 100], &[2, 200]],
        &[&[1, 100], &[2, 200]],
        &[&[7]],
    ),
    (
        "WITH d AS (DELETE FROM src WHERE id = 1 RETURNING *), \
         e AS (SELECT id, v + 1 AS v FROM d) MERGE INTO held USING e ON e.id = held.id \
         WHEN MATCHED THEN UPDATE SET v = e.v",
        &[&[1, 101], &[2, 20]],
        &[&[2, 200]],
        &[],
    ),
    (
        "WITH d AS (DELETE FROM src WHERE id = 2 RETURNING *) MERGE INTO held \
         USING (SELECT * FROM d) x ON x.id = held.id WHEN MATCHED THEN DELETE",
        &[&[1, 10]],
        &[&[1, 100]],
        &[],
    ),
];

/// `MERGE` statements that fail after their `WITH` query has run, and their
/// `SQLSTATE`. PostgreSQL refuses to change a row twice in one statement, which
/// is not tracked here, so a `MERGE` into the written table is not supported.
const FAILING_MERGES: [(&str, &str); 3] = [
    (
        "WITH d AS (DELETE FROM src RETURNING id, v) MERGE INTO held USING d \
         ON d.id = held.id + 1 WHEN NOT MATCHED THEN INSERT VALUES (d.id, d.v)",
        "23505",
    ),
    (
        "WITH d AS (DELETE FROM held WHERE id = 1 RETURNING *) MERGE INTO held USING d \
         ON held.id = d.id WHEN MATCHED THEN UPDATE SET v = 0",
        "0A000",
    ),
    (
        "WITH d AS (UPDATE held SET v = v + 1 WHERE id = 1 RETURNING *) MERGE INTO held \
         USING d ON held.id = d.id WHEN MATCHED THEN DELETE",
        "0A000",
    ),
];

/// A data-changing query inside a data-changing `WITH` query, which
/// PostgreSQL refuses.
const NESTED_CHANGES: [&str; 3] = [
    "WITH u AS (WITH x AS (DELETE FROM src RETURNING *) UPDATE held SET v = 1 WHERE id = 1 \
     RETURNING id) SELECT * FROM u",
    "WITH u AS (WITH x AS (DELETE FROM src RETURNING *) INSERT INTO log VALUES (5) \
     RETURNING id) SELECT * FROM u",
    "WITH u AS (WITH x AS (DELETE FROM src RETURNING *) DELETE FROM held WHERE id = 1 \
     RETURNING id) SELECT * FROM u",
];

/// Statements in which PostgreSQL reads a query of the statement's list beside
/// a `WITH` list inside a write that defines the same name. A copy of the outer
/// query cannot be put there, and the name must not fall back to the table `s`
/// or to the inner query.
const SHADOWED: [&str; 8] = [
    "WITH s AS (SELECT id, v FROM src) UPDATE held SET v = \
     (WITH s AS (SELECT max(v) AS v FROM s) SELECT v FROM s)",
    "WITH s AS (SELECT id, v FROM src) DELETE FROM held WHERE id IN \
     (WITH s AS (SELECT id FROM s WHERE v < 0) SELECT id FROM s)",
    "WITH s AS (SELECT id, v FROM src) INSERT INTO held VALUES \
     (3, (WITH s AS (SELECT max(v) AS v FROM s) SELECT v FROM s))",
    "WITH s AS (SELECT id, v FROM src) INSERT INTO held VALUES (3, 0) \
     RETURNING (WITH s AS (SELECT max(v) AS v FROM s) SELECT v FROM s)",
    "WITH s AS (SELECT id, v FROM src) UPDATE held SET v = \
     (WITH y AS (SELECT max(v) AS v FROM s), s AS (SELECT 5 AS v) SELECT y.v FROM y, s)",
    "WITH s AS (SELECT id, v FROM src), b AS (SELECT max(v) AS v FROM s) UPDATE held SET v = \
     (WITH s AS (SELECT 5 AS v) SELECT b.v FROM b, s)",
    "WITH s AS (SELECT id, v FROM src), u AS (UPDATE held SET v = \
     (WITH s AS (SELECT max(v) AS v FROM s) SELECT v FROM s) RETURNING v) SELECT * FROM u",
    "WITH s AS (SELECT id, v FROM src), u AS (WITH s AS (SELECT max(v) AS v FROM s) \
     UPDATE held SET v = (SELECT v FROM s) RETURNING v) SELECT * FROM u",
];

/// Inner lists that redefine a name without reading the outer query, or read
/// it under another name.
const REDEFINED: [Case; 3] = [
    (
        "WITH s AS (SELECT id, v FROM src) UPDATE held SET v = \
         (WITH s AS (SELECT 5 AS v) SELECT v FROM s) WHERE id = 1",
        HELD,
        &[&[1, 5], &[2, 20]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) UPDATE held SET v = \
         (WITH y AS (SELECT max(v) AS v FROM s) SELECT v FROM y) WHERE id = 1",
        HELD,
        &[&[1, 200], &[2, 20]],
    ),
    (
        "WITH s AS (SELECT id, v FROM src) INSERT INTO held SELECT 3, \
         (WITH s AS (SELECT max(v) AS v FROM s) SELECT v FROM s)",
        HELD,
        &[&[1, 10], &[2, 20], &[3, 200]],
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

#[test]
fn should_read_the_inner_with_list_of_a_data_changing_query() {
    // Arrange
    let expected = INNER_LISTS
        .map(|(sql, returned, held)| (sql, Ok::<_, String>((ints(returned), ints(held)))))
        .to_vec();

    // Act
    let actual = INNER_LISTS
        .map(|(sql, _, _)| {
            let fixture = fixture("with-names-inner-list");
            let result = fixture
                .execute(sql)
                .map(|result| (result.rows().to_vec(), fixture.rows(HELD)))
                .map_err(|error| error.to_string());
            (sql, result)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_run_an_inner_volatile_query_once_for_two_readers() {
    // Arrange
    let expected = VOLATILE_INNER
        .map(|sql| {
            let rows = (ints(&[&[1]]), ints(&[&[1, 1], &[2, 20]]), ints(&[&[2]]));
            (sql, Ok::<_, String>(rows))
        })
        .to_vec();

    // Act
    let actual = VOLATILE_INNER
        .map(|sql| {
            let fixture = fixture("with-names-inner-volatile");
            let outcome = fixture
                .execute(sql)
                .map(|result| {
                    (
                        result.rows().to_vec(),
                        fixture.rows(HELD),
                        fixture.rows("SELECT nextval('q')"),
                    )
                })
                .map_err(|error| error.to_string());
            (sql, outcome)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_read_a_with_query_from_later_parts_of_a_write() {
    // Arrange
    let expected = READ_BY_LATER_PARTS
        .map(|(sql, held, log, next)| {
            let next: &[i64] = &[next];
            let rows = (ints(held), ints(log), ints(&[next]));
            (sql, Ok::<_, String>(rows))
        })
        .to_vec();

    // Act
    let actual = READ_BY_LATER_PARTS
        .map(|(sql, _, _, _)| {
            let fixture = fixture("with-names-later-parts");
            let outcome = fixture
                .execute(sql)
                .map(|_| {
                    (
                        fixture.rows(HELD),
                        fixture.rows("SELECT id FROM log ORDER BY id"),
                        fixture.rows("SELECT nextval('q')"),
                    )
                })
                .map_err(|error| error.to_string());
            (sql, outcome)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_let_merge_read_a_data_changing_query() {
    // Arrange
    let expected = MERGES
        .map(|(sql, held, src, log)| (sql, Ok::<_, String>((ints(held), ints(src), ints(log)))))
        .to_vec();

    // Act
    let actual = MERGES
        .map(|(sql, _, _, _)| {
            let fixture = fixture("with-names-merge");
            let result = fixture
                .execute(sql)
                .map(|_| {
                    (
                        fixture.rows(HELD),
                        fixture.rows("SELECT id, v FROM src ORDER BY id"),
                        fixture.rows("SELECT id FROM log"),
                    )
                })
                .map_err(|error| error.to_string());
            (sql, result)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_keep_every_row_when_a_merge_over_a_data_changing_query_fails() {
    // Arrange
    let untouched = (ints(&[&[1, 10], &[2, 20]]), ints(&[&[1, 100], &[2, 200]]));
    let expected = FAILING_MERGES
        .map(|(sql, state)| (sql, state.to_string(), untouched.clone()))
        .to_vec();

    // Act
    let actual = FAILING_MERGES
        .map(|(sql, _)| {
            let fixture = fixture("with-names-merge-failing");
            let error = fixture.error(sql);
            let state = (
                fixture.rows(HELD),
                fixture.rows("SELECT id, v FROM src ORDER BY id"),
            );
            (sql, error.sql_state().to_string(), state)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_refuse_a_data_changing_query_below_the_top_level() {
    // Arrange
    let untouched = (
        ints(&[&[1, 10], &[2, 20]]),
        ints(&[&[1, 100], &[2, 200]]),
        ints(&[&[0]]),
    );
    let expected = NESTED_CHANGES
        .map(|sql| (sql, "0A000".to_string(), untouched.clone()))
        .to_vec();

    // Act
    let actual = NESTED_CHANGES
        .map(|sql| {
            let fixture = fixture("with-names-nested-changes");
            let code = match fixture.execute(sql) {
                Ok(_) => "accepted".to_string(),
                Err(error) => error.sql_state().to_string(),
            };
            let state = (
                fixture.rows(HELD),
                fixture.rows("SELECT id, v FROM src ORDER BY id"),
                fixture.rows("SELECT count(*) FROM log"),
            );
            (sql, code, state)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_refuse_an_inner_list_that_reads_a_name_it_redefines() {
    // Arrange
    let untouched = ints(&[&[1, 10], &[2, 20]]);
    let expected = SHADOWED
        .map(|sql| (sql, "0A000".to_string(), untouched.clone()))
        .to_vec();

    // Act
    let actual = SHADOWED
        .map(|sql| {
            let fixture = fixture("with-names-shadowed");
            let code = match fixture.execute(sql) {
                Ok(_) => "accepted".to_string(),
                Err(error) => error.sql_state().to_string(),
            };
            (sql, code, fixture.rows(HELD))
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_run_an_inner_list_that_redefines_a_name_of_the_statement() {
    // Arrange
    let expected = REDEFINED
        .map(|(sql, _, rows)| (sql, Ok::<_, String>(ints(rows))))
        .to_vec();

    // Act
    let actual = REDEFINED
        .map(|(sql, check, _)| {
            let fixture = fixture("with-names-redefined");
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

#[path = "with_names_in_writes_scopes.rs"]
mod scopes;

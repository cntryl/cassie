//! A write that reads two tables of one name from different schemas reads each
//! one by its schema (#2330). The expected rows are those of `PostgreSQL` 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{text_rows, with_wire_fixture, Rows, WireSession};
use std::future::Future;

const SETUP: &[&str] = &[
    "CREATE SCHEMA app",
    "CREATE TABLE held (id INT PRIMARY KEY, n INT)",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3), (4, 4)",
    "CREATE TABLE app.held (id INT PRIMARY KEY, n INT)",
    "INSERT INTO app.held VALUES (1, 11), (2, 12), (5, 15)",
    "CREATE TABLE src (id INT, n INT)",
    "INSERT INTO src VALUES (1, 901), (2, 902), (3, 903)",
    "CREATE TABLE app.src (id INT, n INT)",
    "INSERT INTO app.src VALUES (1, 5), (2, 6), (4, 8)",
    "CREATE TABLE \"Src\" (id INT, n INT)",
    "INSERT INTO \"Src\" VALUES (1, 31), (2, 32)",
    "CREATE TABLE app.\"Src\" (id INT, n INT)",
    "INSERT INTO app.\"Src\" VALUES (2, 42), (3, 43)",
    "CREATE VIEW seen AS SELECT id, n FROM src",
    "CREATE VIEW app.seen AS SELECT id, n FROM app.src",
    "CREATE TABLE cap (id INT, n INT)",
    "INSERT INTO cap VALUES (1, 7), (2, 8), (3, 9)",
    "CREATE TABLE extra (id INT, x INT)",
    "INSERT INTO extra VALUES (1, 1), (2, 2)",
];

pub(crate) const HELD: &str = "SELECT id, n FROM held ORDER BY id";

/// A write and the rows of `held` after it, as `id:n`. `BOTH` stands for the two
/// tables `src`, and the write is run with them in either order.
type Case = (&'static str, &'static str);

const UPDATES: [Case; 11] = [
    ("UPDATE held SET n = app.src.n FROM BOTH WHERE held.id = app.src.id AND public.src.id = 3", "1:5 2:6 3:3 4:8"),
    ("UPDATE held SET n = public.src.n FROM BOTH WHERE held.id = public.src.id AND app.src.id = 4", "1:901 2:902 3:903 4:4"),
    ("UPDATE held SET n = app.src.n + public.src.n FROM BOTH WHERE held.id = app.src.id AND app.src.id = public.src.id", "1:906 2:908 3:3 4:4"),
    ("UPDATE held SET n = app.src.n FROM src, app.src WHERE held.id = app.src.id", "1:5 2:6 3:3 4:8"),
    ("UPDATE held SET n = app.src.n FROM src, app.src WHERE held.id = app.src.id AND public.src.id = 3", "1:5 2:6 3:3 4:8"),
    ("UPDATE held SET n = app.src.n FROM public.src JOIN app.src ON app.src.id = public.src.id WHERE held.id = app.src.id", "1:5 2:6 3:3 4:4"),
    ("UPDATE held SET n = app.src.n FROM app.src LEFT JOIN public.src ON app.src.id = public.src.id WHERE held.id = app.src.id AND public.src.id IS NULL", "1:1 2:2 3:3 4:8"),
    ("UPDATE held SET (n, id) = (SELECT app.src.n, app.src.id) FROM BOTH WHERE held.id = app.src.id AND public.src.id = 1", "1:5 2:6 3:3 4:8"),
    ("UPDATE held SET n = q.n FROM BOTH, LATERAL (SELECT app.src.n + 1 AS n) q WHERE held.id = app.src.id AND public.src.id = 1", "1:6 2:7 3:3 4:9"),
    ("UPDATE held SET n = app.seen.n FROM public.seen, app.seen WHERE held.id = app.seen.id AND public.seen.id = 1", "1:5 2:6 3:3 4:8"),
    ("UPDATE held SET n = app.\"Src\".n + src.n FROM public.\"Src\", app.\"Src\", src WHERE held.id = app.\"Src\".id AND public.\"Src\".id = 1 AND src.id = held.id", "1:1 2:944 3:946 4:4"),
];

const DELETES: [Case; 2] = [
    ("DELETE FROM held USING BOTH WHERE held.id = app.src.id AND public.src.id = 3", "3:3"),
    ("DELETE FROM held USING BOTH WHERE held.id = app.src.id AND public.src.id = 3 AND app.src.n > 5", "1:1 3:3"),
];

const MERGES: [Case; 5] = [
    ("MERGE INTO held USING public.src JOIN app.src ON app.src.id = public.src.id ON held.id = app.src.id WHEN MATCHED THEN UPDATE SET n = app.src.n", "1:5 2:6 3:3 4:4"),
    ("MERGE INTO held USING app.src JOIN public.src ON app.src.id = public.src.id ON held.id = app.src.id WHEN MATCHED THEN UPDATE SET n = public.src.n", "1:901 2:902 3:3 4:4"),
    ("MERGE INTO held USING public.src JOIN app.src ON app.src.id = public.src.id + 1 ON held.id = app.src.id WHEN MATCHED AND app.src.n = 6 THEN DELETE WHEN MATCHED THEN UPDATE SET n = app.src.n", "1:1 3:3 4:8"),
    ("MERGE INTO held USING app.src JOIN public.src ON app.src.id = public.src.id + 1 ON held.id = public.src.id + 4 WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT (id, n) VALUES (public.src.id + 10, app.src.n)", "1:1 2:2 3:3 4:4 11:6 13:8"),
    ("MERGE INTO held USING app.src JOIN public.src ON app.src.id = public.src.id + 1 ON held.id = app.src.id WHEN MATCHED AND EXISTS (SELECT 1 FROM cap p WHERE p.id = app.src.id) THEN UPDATE SET n = (SELECT p.n FROM cap p WHERE p.id = public.src.id)", "1:1 2:7 3:3 4:4"),
];

/// The tables are read one and two subqueries down, also beside another one of
/// their name.
const SUBQUERIES: [Case; 5] = [
    ("UPDATE held SET n = (SELECT max(p.n) FROM cap p WHERE p.id <= app.src.id) FROM BOTH WHERE held.id = app.src.id AND public.src.id = 1", "1:7 2:8 3:3 4:9"),
    ("UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id AND public.src.id = 1 AND EXISTS (SELECT 1 FROM held p WHERE p.id = app.src.id AND EXISTS (SELECT 1 FROM cap x WHERE x.id = p.id AND app.src.n < 6))", "1:0 2:2 3:3 4:4"),
    ("UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id AND EXISTS (SELECT 1 FROM app.src p WHERE p.id = public.src.id AND public.src.id = app.src.id)", "1:0 2:0 3:3 4:4"),
    ("UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id AND public.src.id = 1 AND EXISTS (SELECT 1 FROM src WHERE src.id = app.src.id AND src.n = 902)", "1:1 2:0 3:3 4:4"),
    ("DELETE FROM held USING BOTH WHERE held.id = public.src.id AND app.src.id = 4 AND EXISTS (SELECT 1 FROM cap p WHERE p.id = public.src.id AND public.src.n > 901)", "1:1 4:4"),
];

/// The target has the name of its source.
const TARGETS: [Case; 4] = [
    ("UPDATE held SET n = app.held.n FROM app.held WHERE public.held.id = app.held.id", "1:11 2:12 3:3 4:4"),
    ("UPDATE public.held SET n = public.held.n + app.held.n FROM app.held WHERE public.held.id = app.held.id AND app.held.n > 11", "1:1 2:14 3:3 4:4"),
    ("UPDATE public.held SET n = (SELECT max(p.n) FROM cap p WHERE p.id <= app.held.id) FROM app.held WHERE public.held.id = app.held.id", "1:7 2:8 3:3 4:4"),
    ("DELETE FROM public.held USING app.held WHERE public.held.id = app.held.id AND app.held.n > 11", "1:1 3:3 4:4"),
];

/// The rows that a write returns.
const RETURNED: [Case; 5] = [
    ("UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id AND public.src.id = 1 RETURNING held.id, app.src.n, public.src.n", "1:5:901 2:6:901 4:8:901"),
    ("UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id AND public.src.id = 1 RETURNING app.src.*", "1:5 2:6 4:8"),
    ("DELETE FROM held USING BOTH WHERE held.id = public.src.id AND app.src.id = 4 RETURNING app.src.n, public.src.*", "8:1:901 8:2:902 8:3:903"),
    ("UPDATE public.held SET n = 0 FROM app.held WHERE public.held.id = app.held.id RETURNING public.held.*, app.held.n", "1:0:11 2:0:12"),
    ("MERGE INTO held USING app.src JOIN public.src ON app.src.id = public.src.id + 1 ON held.id = app.src.id WHEN MATCHED THEN DELETE RETURNING app.src.n, public.src.n", "6:901 8:903"),
];

/// Two items of one name that no schema tells apart.
const REPEATED: [&str; 4] = [
    "UPDATE held SET n = 1 FROM cap AS src, src WHERE held.id = src.id",
    "UPDATE held SET n = 1 FROM src, public.src WHERE held.id = src.id",
    "DELETE FROM held USING app.src, app.src WHERE held.id = 1",
    "WITH src AS (SELECT 1 AS id) UPDATE held SET n = 1 FROM src, app.src WHERE held.id = src.id",
];

/// Only `extra` has a column `x`.
const UNKNOWN: [&str; 3] = [
    "UPDATE extra SET x = 0 FROM \"Src\" WHERE extra.id = \"Src\".id AND EXISTS (SELECT 1 FROM src WHERE src.id = \"Src\".id) RETURNING \"Src\".x",
    "DELETE FROM extra USING \"Src\" WHERE extra.id = \"Src\".id AND \"Src\".x = 1 AND EXISTS (SELECT 1 FROM src WHERE src.id = \"Src\".id)",
    "MERGE INTO extra USING \"Src\" ON extra.id = \"Src\".id WHEN MATCHED AND \"Src\".x = 1 AND EXISTS (SELECT 1 FROM src WHERE src.id = \"Src\".id) THEN DELETE",
];

/// Each case with its tables `src` in both orders.
pub(crate) fn in_both_orders(
    cases: &[(&'static str, &'static str)],
) -> Vec<(String, &'static str)> {
    let mut found = Vec::new();
    for (write, expected) in cases {
        found.push((write.replace("BOTH", "public.src, app.src"), *expected));
        if write.contains("BOTH") {
            found.push((write.replace("BOTH", "app.src, public.src"), *expected));
        }
    }
    found
}

/// Runs `scenario` in a session of a server that holds the tables.
fn in_session<Scenario, Running, Output>(scenario: Scenario) -> Output
where
    Scenario: FnOnce(WireSession) -> Running,
    Running: Future<Output = Output>,
{
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        scenario(session).await
    })
}

/// What each write returns and the rows of `held` after it. A write is undone
/// before the next one.
pub(crate) fn run(
    cases: &[(String, &'static str)],
    parameters: &'static [&'static str],
) -> Vec<(Rows, Rows)> {
    let writes: Vec<String> = cases.iter().map(|(write, _)| write.clone()).collect();
    in_session(|mut session| async move {
        let mut found = Vec::new();
        for write in &writes {
            session.rows("BEGIN").await;
            let mut returned = if parameters.is_empty() {
                session.rows(write).await
            } else {
                session.extended_rows(write, parameters).await
            };
            returned.sort();
            found.push((returned, session.rows(HELD).await));
            session.rows("ROLLBACK").await;
        }
        found
    })
}

/// The error of each write, and the rows of `query` after all of them.
pub(crate) fn refused(
    writes: &[impl AsRef<str>],
    query: &'static str,
) -> (Vec<Option<String>>, Rows) {
    let writes: Vec<String> = writes.iter().map(|sql| sql.as_ref().to_owned()).collect();
    in_session(|mut session| async move {
        let mut codes = Vec::new();
        for write in &writes {
            codes.push(wire::error_code(&session.frames(write).await));
        }
        (codes, session.rows(query).await)
    })
}

pub(crate) fn assert_returned(cases: &[(String, &'static str)], found: Vec<(Rows, Rows)>) {
    for ((sql, expected), (returned, _)) in cases.iter().zip(found) {
        assert_eq!(returned, text_rows(expected), "{sql}");
    }
}

pub(crate) fn assert_held(cases: &[(String, &'static str)], found: Vec<(Rows, Rows)>) {
    for ((write, held), (_, found)) in cases.iter().zip(found) {
        assert_eq!(found, text_rows(held), "{write}");
    }
}

#[test]
fn should_update_from_the_table_of_the_named_schema() {
    // Arrange
    let cases = in_both_orders(&UPDATES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_delete_by_the_table_of_the_named_schema() {
    // Arrange
    let cases = in_both_orders(&DELETES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_merge_from_the_table_of_the_named_schema() {
    // Arrange
    let cases = in_both_orders(&MERGES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_read_the_table_of_the_named_schema_in_the_subqueries_of_a_write() {
    // Arrange
    let cases = in_both_orders(&SUBQUERIES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_write_a_table_from_one_of_its_name_in_another_schema() {
    // Arrange
    let cases = in_both_orders(&TARGETS);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_return_the_columns_of_the_table_of_the_named_schema() {
    // Arrange
    let cases = in_both_orders(&RETURNED);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}

#[test]
fn should_bind_parameters_beside_two_tables_of_one_name() {
    // Arrange
    let cases = in_both_orders(&[
        ("UPDATE held SET n = app.src.n + $1 FROM BOTH WHERE held.id = app.src.id AND public.src.id = $2", "1:9 2:10 3:3 4:12"),
        ("DELETE FROM held USING BOTH WHERE held.id = app.src.id AND app.src.n > $1 AND public.src.id = $2 - 1", "3:3"),
        ("DELETE FROM held USING BOTH WHERE held.id = app.src.id AND app.src.n > $1 + 1 AND public.src.id = $2", "1:1 3:3"),
    ]);

    // Act
    let found = run(&cases, &["4", "3"]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_refuse_two_sources_of_one_name_that_no_schema_tells_apart() {
    // Arrange
    let expected = REPEATED.map(|_| Some("42712".to_owned()));

    // Act
    let (codes, held) = refused(&REPEATED, HELD);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

#[test]
fn should_refuse_a_column_that_only_the_target_has_beside_a_table_in_another_case() {
    // Arrange
    let expected = UNKNOWN.map(|_| Some("42703".to_owned()));

    // Act
    let (codes, extra) = refused(&UNKNOWN, "SELECT id, x FROM extra ORDER BY id");

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(extra, text_rows("1:1 2:2"));
}

/// A control: these are refused, and the last one runs, also without private
/// names for the tables.
#[test]
fn should_keep_the_names_that_tables_of_one_name_do_not_change() {
    // Arrange
    let expected = ["42712", "42703", "42703", "42P01"].map(|code| Some(code.to_owned()));
    let joined = in_both_orders(&[(
        "UPDATE held SET n = app.src.n FROM app.src, src JOIN cap ON src.id = cap.id WHERE held.id = app.src.id AND cap.id = 3",
        "1:5 2:6 3:3 4:8",
    )]);

    // Act
    let (codes, held) = refused(
        &[
            "MERGE INTO public.held USING app.held ON public.held.id = app.held.id WHEN MATCHED THEN DELETE",
            "UPDATE held SET n = 0 FROM public.src, app.src WHERE held.id = app.src.nope",
            "UPDATE held SET n = app.src.nope FROM app.src, public.src WHERE held.id = app.src.id",
            "UPDATE held SET n = 0 FROM app.src, public.src WHERE held.id = nope.src.id",
        ],
        HELD,
    );
    let found = run(&joined, &[]);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
    assert_held(&joined, found);
}

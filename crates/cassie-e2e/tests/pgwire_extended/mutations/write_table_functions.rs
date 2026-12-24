//! A write calls functions whose bodies read tables (#2123). The expected rows
//! are those of PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const SETUP: [&str; 10] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE source (id INT PRIMARY KEY, v INT)",
    "CREATE FUNCTION top_source() RETURNS INT AS '(SELECT max(v) FROM source)'",
    "CREATE FUNCTION src_plus(n INT) RETURNS INT AS '(SELECT v + n FROM source WHERE id = 1)'",
    "CREATE FUNCTION no_row() RETURNS INT AS '(SELECT v FROM source WHERE id = 99)'",
    "CREATE FUNCTION many_rows() RETURNS INT AS '(SELECT v FROM source)'",
    "CREATE FUNCTION top_held() RETURNS INT AS '(SELECT max(v) FROM held)'",
    "CREATE FUNCTION steady_held() RETURNS INT STABLE AS '(SELECT max(v) FROM held)'",
    "CREATE FUNCTION add_one(n INT) RETURNS INT AS 'n + 1'",
    "CREATE FUNCTION outer_top() RETURNS INT AS 'top_source() + 1'",
];
const ROWS: [&str; 2] = [
    "INSERT INTO source VALUES (1, 9), (2, 4)",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3), (4, 4)",
];
const UNCHANGED: &str = "1=1 2=2 3=3 4=4";

/// A statement, what it returns and the rows of `held` after it.
type Case = (&'static str, &'static str, &'static str);

/// The statements of the issue.
const POSITIONS: [Case; 8] = [
    (
        "UPDATE held SET v = top_source() WHERE id = 1",
        "",
        "1=9 2=2 3=3 4=4",
    ),
    (
        "UPDATE held SET v = 3 WHERE id = 1 AND v < top_source()",
        "",
        "1=3 2=2 3=3 4=4",
    ),
    (
        "UPDATE held SET v = 4 WHERE id = 1 RETURNING top_source()",
        "9",
        "1=4 2=2 3=3 4=4",
    ),
    (
        "DELETE FROM held WHERE id = 2 AND v < top_source()",
        "",
        "1=1 3=3 4=4",
    ),
    (
        "INSERT INTO held VALUES (11, top_source())",
        "",
        "1=1 2=2 3=3 4=4 11=9",
    ),
    (
        "INSERT INTO held VALUES (13, 1) RETURNING top_source()",
        "9",
        "1=1 2=2 3=3 4=4 13=1",
    ),
    (
        "INSERT INTO held VALUES (3, 1) ON CONFLICT (id) DO UPDATE SET v = top_source()",
        "",
        "1=1 2=2 3=9 4=4",
    ),
    (
        "MERGE INTO held USING source ON held.id = 4 AND source.id = 1 \
         WHEN MATCHED THEN UPDATE SET v = top_source()",
        "",
        "1=1 2=2 3=3 4=9",
    ),
];

/// Functions with arguments, functions that call functions and several rows.
const ARGUMENTS: [Case; 7] = [
    (
        "UPDATE held SET v = src_plus(held.v) RETURNING id, v",
        "1,10 2,11 3,12 4,13",
        "1=10 2=11 3=12 4=13",
    ),
    (
        "UPDATE held SET v = outer_top() WHERE id = 2 RETURNING v",
        "10",
        "1=1 2=10 3=3 4=4",
    ),
    (
        "DELETE FROM held WHERE v < src_plus(-7) RETURNING id",
        "1",
        "2=2 3=3 4=4",
    ),
    (
        "INSERT INTO held VALUES (3, 1) ON CONFLICT (id) DO UPDATE \
         SET v = src_plus(excluded.v) WHERE held.v < top_source() RETURNING v",
        "10",
        "1=1 2=2 3=10 4=4",
    ),
    (
        "INSERT INTO held VALUES (11, src_plus(1)), (12, src_plus(2)) RETURNING id, v",
        "11,10 12,11",
        "1=1 2=2 3=3 4=4 11=10 12=11",
    ),
    (
        "MERGE INTO held USING source ON held.id = source.id \
         WHEN MATCHED AND held.v < top_source() THEN UPDATE SET v = src_plus(source.v) \
         WHEN NOT MATCHED THEN INSERT VALUES (top_source(), source.v)",
        "",
        "1=18 2=13 3=3 4=4",
    ),
    (
        "MERGE INTO held USING source ON held.id = source.id + top_source() - 9 \
         WHEN MATCHED THEN DELETE RETURNING held.id, top_source()",
        "1,9 2,9",
        "3=3 4=4",
    ),
];

/// A body without a row is null and one with several rows fails.
const CARDINALITY: [Case; 3] = [
    (
        "UPDATE held SET v = no_row() WHERE id = 1 RETURNING v",
        "null",
        "1=null 2=2 3=3 4=4",
    ),
    (
        "UPDATE held SET v = many_rows() WHERE id = 1",
        "21000",
        UNCHANGED,
    ),
    (
        "INSERT INTO held VALUES (11, many_rows())",
        "21000",
        UNCHANGED,
    ),
];

/// A volatile function that reads the written table would have to see the rows
/// the statement has written so far.
const READS_THE_TARGET: [Case; 6] = [
    ("UPDATE held SET v = top_held() + 1", "0A000", UNCHANGED),
    ("DELETE FROM held WHERE v < top_held()", "0A000", UNCHANGED),
    (
        "UPDATE held SET v = 1 WHERE id = 1 RETURNING top_held()",
        "0A000",
        UNCHANGED,
    ),
    (
        "INSERT INTO held VALUES (11, top_held()), (12, top_held())",
        "0A000",
        UNCHANGED,
    ),
    (
        "INSERT INTO held VALUES (11, 1) RETURNING top_held()",
        "0A000",
        UNCHANGED,
    ),
    (
        "MERGE INTO held USING source ON held.id = source.id \
         WHEN MATCHED THEN UPDATE SET v = top_held()",
        "0A000",
        UNCHANGED,
    ),
];

/// Where the rows as they were when the statement began are the right ones.
const STATEMENT_START: [Case; 4] = [
    (
        "UPDATE held SET v = steady_held() RETURNING id, v",
        "1,4 2,4 3,4 4,4",
        "1=4 2=4 3=4 4=4",
    ),
    (
        "INSERT INTO held VALUES (top_held() + 1, top_held()) RETURNING id, v",
        "5,4",
        "1=1 2=2 3=3 4=4 5=4",
    ),
    (
        "INSERT INTO held VALUES (3, 0) ON CONFLICT (id) DO UPDATE \
         SET v = top_held() + 1 RETURNING v",
        "5",
        "1=1 2=2 3=5 4=4",
    ),
    (
        "UPDATE held SET v = add_one(v) WHERE id = add_one(0) RETURNING v",
        "2",
        "1=2 2=2 3=3 4=4",
    ),
];

#[test]
fn should_call_a_table_reading_function_in_every_position_of_a_write() {
    // Arrange
    let expected = expectations(&POSITIONS);

    // Act
    let outcomes = run(&POSITIONS);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_pass_the_rows_of_a_write_to_a_table_reading_function() {
    // Arrange
    let expected = expectations(&ARGUMENTS);

    // Act
    let outcomes = run(&ARGUMENTS);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_follow_the_row_count_of_a_function_body_in_a_write() {
    // Arrange
    let expected = expectations(&CARDINALITY);

    // Act
    let outcomes = run(&CARDINALITY);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_refuse_a_volatile_function_that_reads_the_written_table() {
    // Arrange
    let expected = expectations(&READS_THE_TARGET);

    // Act
    let outcomes = run(&READS_THE_TARGET);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_read_the_rows_as_they_were_when_the_write_began() {
    // Arrange
    let expected = expectations(&STATEMENT_START);

    // Act
    let outcomes = run(&STATEMENT_START);

    // Assert
    assert_eq!(outcomes, expected);
}

type Outcome = (&'static str, String, String);

fn expectations(cases: &[Case]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, returned, after)| (*sql, (*returned).to_owned(), (*after).to_owned()))
        .collect()
}

/// Runs each statement on the same rows. A refused one returns its error code.
fn run(cases: &'static [Case]) -> Vec<Outcome> {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut outcomes = Vec::new();
        for (sql, ..) in cases {
            reset(&mut session).await;
            let frames = session.frames(sql).await;
            let returned = wire::error_code(&frames).unwrap_or_else(|| {
                let mut rows = render(wire::data_rows(&frames), ",");
                rows.sort();
                rows.join(" ")
            });
            let after = session.rows("SELECT id, v FROM held ORDER BY id").await;
            outcomes.push((*sql, returned, render(after, "=").join(" ")));
        }
        outcomes
    })
}

async fn reset(session: &mut WireSession) {
    for sql in ["DELETE FROM held", "DELETE FROM source"] {
        session.rows(sql).await;
    }
    for sql in ROWS {
        session.rows(sql).await;
    }
}

/// Each row with its cells joined by `separator`.
fn render(rows: Rows, separator: &str) -> Vec<String> {
    rows.into_iter()
        .map(|row| {
            let cells = row
                .into_iter()
                .map(|cell| cell.unwrap_or_else(|| "null".to_owned()));
            cells.collect::<Vec<_>>().join(separator)
        })
        .collect()
}

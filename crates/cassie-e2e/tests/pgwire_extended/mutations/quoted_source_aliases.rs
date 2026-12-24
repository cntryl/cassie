//! A quoted alias with capitals names the source of a write as it is written
//! (#2148). The expected values are those of PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const SETUP: [&str; 3] = [
    "CREATE TABLE source (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE note (id TEXT PRIMARY KEY, source_id INT, body TEXT)",
    "CREATE TABLE other (id INT PRIMARY KEY, sid INT)",
];
const ROWS: [&str; 3] = [
    "INSERT INTO source VALUES (1, 100), (3, 300)",
    "INSERT INTO note VALUES ('n1', 1, 'a'), ('n3', 3, 'bb')",
    "INSERT INTO other VALUES (10, 1), (30, 3)",
];

/// Each statement, what it returns and the rows of `source` after it.
const ISSUE: [(&str, &str, &str); 5] = [
    (
        "UPDATE source t SET v = 7 FROM note AS \"N\" WHERE \"N\".source_id = t.id \
         RETURNING t.id, \"N\".body",
        "1,a 3,bb",
        "1=7 3=7",
    ),
    (
        "DELETE FROM source USING note AS \"N\" \
         WHERE \"N\".source_id = source.id AND \"N\".id = 'n1' RETURNING source.id",
        "1",
        "3=300",
    ),
    (
        "MERGE INTO source t USING note AS \"N\" ON \"N\".source_id = t.id \
         WHEN MATCHED THEN UPDATE SET v = length(\"N\".body)",
        "",
        "1=1 3=2",
    ),
    (
        "UPDATE source t SET v = 8 FROM note AS \"N\" WHERE \"N\".source_id = t.id \
         RETURNING \"N\".*, t.v",
        "n1,1,a,8 n3,3,bb,8",
        "1=8 3=8",
    ),
    (
        "WITH u AS (UPDATE source t SET v = 12 FROM note AS \"N\" \
         WHERE \"N\".source_id = t.id RETURNING t.id, \"N\".body) \
         SELECT id, body FROM u ORDER BY id",
        "1,a 3,bb",
        "1=12 3=12",
    ),
];

/// Joins of several quoted names and names that differ only in case.
const JOINS: [(&str, &str, &str); 7] = [
    (
        "UPDATE source t SET v = 9 FROM note AS \"N\" JOIN note AS \"M\" ON \"M\".id = \"N\".id \
         WHERE \"N\".source_id = t.id RETURNING t.id, \"M\".body, \"N\".id",
        "1,a,n1 3,bb,n3",
        "1=9 3=9",
    ),
    (
        "UPDATE source t SET v = \"N\".source_id + n.id FROM note AS \"N\", other AS n \
         WHERE \"N\".source_id = t.id AND n.sid = t.id RETURNING t.id, t.v",
        "1,11 3,33",
        "1=11 3=33",
    ),
    (
        "UPDATE source t SET v = 11 FROM note AS \"N\", other AS n \
         WHERE n.sid = t.id AND \"N\".source_id = n.sid AND \"N\".id = 'n3' \
         RETURNING t.id, n.id, \"N\".body, n.*",
        "3,30,bb,30,3",
        "1=100 3=11",
    ),
    (
        "WITH \"D\" AS (SELECT source_id, body FROM note) \
         UPDATE source t SET v = 13 FROM \"D\" WHERE \"D\".source_id = t.id \
         RETURNING t.id, \"D\".body",
        "1,a 3,bb",
        "1=13 3=13",
    ),
    (
        "UPDATE source t SET v = 14 FROM (SELECT source_id, body FROM note) AS \"S\" \
         WHERE \"S\".source_id = t.id RETURNING t.id, \"S\".*",
        "1,1,a 3,3,bb",
        "1=14 3=14",
    ),
    (
        "UPDATE source t SET v = 15 FROM generate_series(1, 2) AS \"G\" WHERE \"G\" = t.id \
         RETURNING t.id",
        "1",
        "1=15 3=300",
    ),
    (
        "DELETE FROM source t USING note AS \"N\" JOIN other AS \"M\" ON \"M\".sid = \"N\".source_id \
         WHERE \"M\".sid = t.id AND \"M\".id = 30 RETURNING t.id, \"N\".body",
        "3,bb",
        "1=100",
    ),
];

/// Subqueries that name a quoted relation around them, and a quoted relation of
/// their own.
const SUBQUERIES: [(&str, &str, &str); 7] = [
    (
        "UPDATE source t SET v = (SELECT count(*) FROM other x WHERE x.sid <= \"N\".source_id) \
         FROM note AS \"N\" WHERE \"N\".source_id = t.id RETURNING t.id, t.v",
        "1,1 3,2",
        "1=1 3=2",
    ),
    (
        "UPDATE source AS \"T\" SET v = (SELECT count(*) FROM note n WHERE n.source_id <= \"T\".id) \
         RETURNING \"T\".id, \"T\".v",
        "1,1 3,2",
        "1=1 3=2",
    ),
    (
        "DELETE FROM source AS \"T\" WHERE EXISTS \
         (SELECT 1 FROM note n WHERE n.source_id = \"T\".id AND n.id = 'n3') RETURNING \"T\".id",
        "3",
        "1=100",
    ),
    (
        "UPDATE source t SET v = (SELECT count(*) FROM other x WHERE x.sid <= \"n x\".source_id) \
         FROM note AS \"n x\" WHERE \"n x\".source_id = t.id RETURNING t.id, t.v",
        "1,1 3,2",
        "1=1 3=2",
    ),
    (
        "MERGE INTO source t USING note AS \"N\" ON \"N\".source_id = t.id AND t.id = 3 \
         WHEN MATCHED THEN UPDATE SET v = \
         (SELECT count(*) FROM other x WHERE x.sid <= \"N\".source_id)",
        "",
        "1=100 3=2",
    ),
    (
        "INSERT INTO source AS \"H\" VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT count(*) + \"H\".v FROM note n WHERE n.source_id <= \"H\".id) \
         RETURNING v",
        "101",
        "1=101 3=300",
    ),
    (
        "INSERT INTO source VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT \"X\".id FROM other AS \"X\" WHERE \"X\".sid = source.id) RETURNING v",
        "10",
        "1=10 3=300",
    ),
];

/// Qualifiers that differ in case from the name they would have to mean.
const WRONG_CASE: [&str; 5] = [
    "UPDATE source t SET v = 7 FROM note AS \"N\" WHERE n.source_id = t.id",
    "UPDATE source t SET v = 7 FROM note AS \"N\" WHERE \"n\".source_id = t.id",
    "UPDATE source t SET v = 7 FROM note AS N WHERE \"N\".source_id = t.id",
    "DELETE FROM source t USING note AS \"N\" WHERE \"N\".source_id = t.id RETURNING n.*",
    "MERGE INTO source t USING note AS \"N\" ON n.source_id = t.id WHEN MATCHED THEN DELETE",
];

#[test]
fn should_run_a_write_over_a_quoted_source_alias() {
    // Arrange
    let expected = expectations(&ISSUE);

    // Act
    let outcomes = run(&ISSUE);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_keep_quoted_names_apart_in_a_joined_write() {
    // Arrange
    let expected = expectations(&JOINS);

    // Act
    let outcomes = run(&JOINS);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_correlate_a_subquery_of_a_write_with_a_quoted_name() {
    // Arrange
    let expected = expectations(&SUBQUERIES);

    // Act
    let outcomes = run(&SUBQUERIES);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_refuse_a_source_qualifier_in_the_wrong_case() {
    // Arrange
    let expected = WRONG_CASE.map(|sql| (sql, true, "1=100 3=300".to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for sql in WRONG_CASE {
            reset(&mut session).await;
            let refused = wire::error_code(&session.frames(sql).await).is_some();
            outcomes.push((sql, refused, source(&mut session).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

type Outcome = (&'static str, String, String);

fn expectations(cases: &[(&'static str, &str, &str)]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, returned, after)| (*sql, (*returned).to_owned(), (*after).to_owned()))
        .collect()
}

/// Runs each statement on the same rows. A refused one returns its error code.
fn run(cases: &'static [(&'static str, &'static str, &'static str)]) -> Vec<Outcome> {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, ..) in cases {
            reset(&mut session).await;
            let frames = session.frames(sql).await;
            let returned =
                wire::error_code(&frames).unwrap_or_else(|| render(wire::data_rows(&frames), ","));
            outcomes.push((*sql, returned, source(&mut session).await));
        }
        outcomes
    })
}

async fn prepare(session: &mut WireSession) {
    for sql in SETUP {
        session.rows(sql).await;
    }
}

async fn reset(session: &mut WireSession) {
    for sql in [
        "DELETE FROM source",
        "DELETE FROM note",
        "DELETE FROM other",
    ] {
        session.rows(sql).await;
    }
    for sql in ROWS {
        session.rows(sql).await;
    }
}

async fn source(session: &mut WireSession) -> String {
    let rows = session.rows("SELECT id, v FROM source ORDER BY id").await;
    render(rows, "=")
}

/// The rows in order, each with its cells joined by `separator`.
fn render(rows: Rows, separator: &str) -> String {
    let mut rows = rows
        .into_iter()
        .map(|row| {
            let cells = row.into_iter().map(Option::unwrap_or_default);
            cells.collect::<Vec<_>>().join(separator)
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows.join(" ")
}

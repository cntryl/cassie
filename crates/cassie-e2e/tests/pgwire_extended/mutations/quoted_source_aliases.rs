//! A quoted name with capitals names the target or the source of a write as it
//! is written (#2148). The expected values are those of PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const SETUP: [&str; 4] = [
    "CREATE TABLE source (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE note (id TEXT PRIMARY KEY, source_id INT, body TEXT)",
    "CREATE TABLE other (id INT PRIMARY KEY, sid INT)",
    "CREATE TABLE \"Held\" (id INT PRIMARY KEY, v INT)",
];
const ROWS: [&str; 4] = [
    "INSERT INTO source VALUES (1, 100), (3, 300)",
    "INSERT INTO note VALUES ('n1', 1, 'a'), ('n3', 3, 'bb')",
    "INSERT INTO other VALUES (10, 1), (30, 3)",
    "INSERT INTO \"Held\" VALUES (1, 10), (3, 30)",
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
const SUBQUERIES: [(&str, &str, &str); 9] = [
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
    (
        "UPDATE source SET (v) = (SELECT source.id * length(\"Source\".body) \
         FROM note AS \"Source\" WHERE \"Source\".source_id = source.id)",
        "",
        "1=1 3=6",
    ),
    (
        "UPDATE \"Held\" AS held SET (v) = (SELECT held.id * 100 FROM note AS \"Held\" \
         WHERE \"Held\".source_id = held.id) RETURNING held.id, v",
        "1,100 3,300",
        "1=100 3=300",
    ),
];

/// Subqueries and sources beside a target with a quoted alias.
const ALIASED_TARGETS: [(&str, &str, &str); 9] = [
    (
        "DELETE FROM source AS \"T\" WHERE (SELECT count(*) FROM note n \
         WHERE n.source_id = \"T\".id AND n.id = 'n3') = 1 RETURNING \"T\".id",
        "3",
        "1=100",
    ),
    (
        "UPDATE source AS \"T\" SET v = 0 WHERE EXISTS \
         (SELECT 1 FROM note n WHERE n.source_id = \"T\".id AND n.id = 'n1') \
         RETURNING \"T\".id, \"T\".v",
        "1,0",
        "1=0 3=300",
    ),
    (
        "UPDATE source AS \"T\" SET v = (SELECT count(*) FROM note n WHERE n.source_id <= \
         (SELECT max(x.sid) FROM other x WHERE x.sid <= \"T\".id))",
        "",
        "1=1 3=2",
    ),
    (
        "UPDATE source AS \"T\" SET (v) = \
         (SELECT count(*) FROM note n WHERE n.source_id <= \"T\".id)",
        "",
        "1=1 3=2",
    ),
    (
        "UPDATE source AS \"n x\" SET v = \
         (SELECT count(*) FROM note n WHERE n.source_id <= \"n x\".id) RETURNING \"n x\".*",
        "1,1 3,2",
        "1=1 3=2",
    ),
    (
        "MERGE INTO source AS \"T\" USING note AS n ON n.source_id = \"T\".id \
         WHEN MATCHED THEN UPDATE SET v = \
         (SELECT count(*) FROM other x WHERE x.sid <= \"T\".id)",
        "",
        "1=1 3=2",
    ),
    (
        "WITH u AS (UPDATE source AS \"T\" SET v = 9 WHERE EXISTS \
         (SELECT 1 FROM note n WHERE n.source_id = \"T\".id AND n.id = 'n3') \
         RETURNING \"T\".id, \"T\".v) SELECT id, v FROM u",
        "3,9",
        "1=100 3=9",
    ),
    (
        "UPDATE source AS \"T\" SET v = 1 FROM note AS t \
         WHERE t.source_id = \"T\".id AND t.id = 'n3' RETURNING \"T\".id, t.id",
        "3,n3",
        "1=100 3=1",
    ),
    (
        "UPDATE source AS \"T\" SET v = 1 FROM note AS \"T\" WHERE \"T\".source_id = 1",
        "42712",
        "1=100 3=300",
    ),
];

/// The same where the target is a table with a quoted name.
const QUOTED_TABLES: [(&str, &str, &str); 5] = [
    (
        "UPDATE \"Held\" SET v = (SELECT count(*) FROM note n WHERE n.source_id <= \"Held\".id) \
         RETURNING \"Held\".id, v",
        "1,1 3,2",
        "1=100 3=300",
    ),
    (
        "DELETE FROM \"Held\" WHERE EXISTS \
         (SELECT 1 FROM note n WHERE n.source_id = \"Held\".id AND n.id = 'n3') \
         RETURNING \"Held\".id, \"Held\".v",
        "3,30",
        "1=100 3=300",
    ),
    (
        "UPDATE \"Held\" SET v = source.v FROM source WHERE source.id = \"Held\".id \
         RETURNING \"Held\".*",
        "1,100 3,300",
        "1=100 3=300",
    ),
    (
        "DELETE FROM source USING \"Held\" \
         WHERE \"Held\".id = source.id AND \"Held\".v = 30 RETURNING source.id",
        "3",
        "1=100",
    ),
    (
        "DELETE FROM \"Held\" USING \"Held\" WHERE id = 1",
        "42712",
        "1=100 3=300",
    ),
];

/// Each statement with its parameters, what it returns and the rows of `source`
/// after it.
const BOUND: [(&str, &[&str], &str, &str); 3] = [
    (
        "UPDATE source AS \"T\" SET v = \
         (SELECT count(*) FROM note n WHERE n.source_id <= \"T\".id AND n.id <> $1) \
         WHERE \"T\".id > $2 RETURNING \"T\".id, \"T\".v",
        &["zz", "0"],
        "1,1 3,2",
        "1=1 3=2",
    ),
    (
        "DELETE FROM source AS \"T\" WHERE EXISTS \
         (SELECT 1 FROM note n WHERE n.source_id = \"T\".id AND n.id = $1) RETURNING \"T\".id",
        &["n3"],
        "3",
        "1=100",
    ),
    (
        "UPDATE source AS \"T\" SET (v) = \
         (SELECT count(*) FROM note n WHERE n.source_id <= \"T\".id AND n.id <> $1) \
         RETURNING v",
        &["n1"],
        "0 1",
        "1=0 3=1",
    ),
];

/// Writes that read their target through a quoted name, run by a role that may
/// change `held` but not read it.
const UNREADABLE: [&str; 9] = [
    "UPDATE held AS \"T\" SET v = 1 FROM helper h WHERE h.id = \"T\".id AND \"T\".v > 0",
    "UPDATE held AS \"T\" SET v = \"T\".v + 1 RETURNING \"T\".v",
    "UPDATE held AS \"T\" SET v = 1 WHERE \"T\".v > 0",
    "UPDATE held AS \"T\" SET v = 1 RETURNING \"T\".*",
    "UPDATE held AS \"n x\" SET v = \"n x\".v",
    "DELETE FROM held AS \"T\" USING helper h WHERE h.id = \"T\".id AND \"T\".v > 0",
    "DELETE FROM held AS \"T\" WHERE EXISTS (SELECT 1 FROM helper h WHERE \"T\".v > 0)",
    "MERGE INTO held AS \"T\" USING helper h ON h.id = \"T\".id AND \"T\".v > 0 \
     WHEN MATCHED THEN UPDATE SET v = 1",
    "INSERT INTO held AS \"T\" VALUES (2, 0) RETURNING \"T\".v",
];

/// Spellings of the target that PostgreSQL does not know. Each must be refused
/// for that role as well.
const MISSPELLED: [&str; 2] = [
    "UPDATE held SET v = \"HELD\".v + 0 RETURNING \"HELD\".v",
    "UPDATE held AS t SET v = \"T\".v + 0 RETURNING \"T\".v",
];

/// The role needs no `SELECT` for these.
const BLIND: [&str; 3] = [
    "UPDATE held AS \"T\" SET v = 5",
    "UPDATE held AS \"T\" SET v = h.id FROM helper AS h",
    "DELETE FROM held AS \"T\" USING helper h WHERE h.id = 99",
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
fn should_correlate_a_subquery_of_a_write_with_a_quoted_target() {
    // Arrange
    let expected = expectations(&ALIASED_TARGETS);

    // Act
    let outcomes = run(&ALIASED_TARGETS);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_name_a_quoted_table_in_a_write_over_other_relations() {
    // Arrange
    let expected = expectations(&QUOTED_TABLES);

    // Act
    let outcomes = run(&QUOTED_TABLES);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_bind_parameters_beside_a_quoted_target() {
    // Arrange
    let expected =
        BOUND.map(|(sql, _, returned, after)| (sql, returned.to_owned(), after.to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, parameters, ..) in BOUND {
            reset(&mut session).await;
            let rows = session.extended_rows(sql, parameters).await;
            outcomes.push((sql, render(rows, ","), source(&mut session).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes.as_slice(), expected.as_slice());
}

#[test]
fn should_require_select_for_a_target_read_through_a_quoted_name() {
    // Arrange
    let refused = (Some("42501".to_owned()), "1=4242".to_owned());

    // Act
    let (unreadable, misspelled, blind) = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        let role = format!(
            "CREATE ROLE row_writer LOGIN PASSWORD '{}'",
            test_root_password()
        );
        for sql in [
            role.as_str(),
            "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
            "CREATE TABLE helper (id INT PRIMARY KEY)",
            "INSERT INTO helper VALUES (1)",
            "GRANT CONNECT ON DATABASE postgres TO row_writer",
            "GRANT USAGE ON SCHEMA public TO row_writer",
            "GRANT SELECT ON TABLE helper TO row_writer",
            "GRANT INSERT, UPDATE, DELETE ON TABLE held TO row_writer",
        ] {
            admin.rows(sql).await;
        }
        let mut writer = fixture.connect_as("row_writer", test_root_password()).await;
        let mut outcomes = Vec::new();
        for sql in UNREADABLE.into_iter().chain(MISSPELLED).chain(BLIND) {
            admin.rows("DELETE FROM held").await;
            admin.rows("INSERT INTO held VALUES (1, 4242)").await;
            let error = wire::error_code(&writer.frames(sql).await);
            let held = render(admin.rows("SELECT id, v FROM held").await, "=");
            outcomes.push((sql, (error, held)));
        }
        let blind = outcomes.split_off(UNREADABLE.len() + MISSPELLED.len());
        let misspelled = outcomes.split_off(UNREADABLE.len());
        (outcomes, misspelled, blind)
    });

    // Assert
    assert_eq!(unreadable, UNREADABLE.map(|sql| (sql, refused.clone())));
    for (sql, (error, held)) in misspelled {
        assert!(error.is_some(), "{sql}");
        assert_eq!(held, "1=4242", "{sql}");
    }
    assert_eq!(
        blind,
        [
            (BLIND[0], (None, "1=5".to_owned())),
            (BLIND[1], (None, "1=1".to_owned())),
            (BLIND[2], (None, "1=4242".to_owned())),
        ]
    );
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
        "DELETE FROM \"Held\"",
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

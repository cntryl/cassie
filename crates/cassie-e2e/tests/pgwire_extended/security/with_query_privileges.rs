//! A role without administrative rights needs privileges on the tables a
//! `WITH` query reads, and none on the name of the query (#2122).

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture, WireSession};

#[path = "with_query_privileges_scopes.rs"]
mod scopes;

const ROLE: &str = "with_reader";

/// The role may read `source` and read and write `held` and `log`; `hidden` is
/// not granted.
const SETUP: [&str; 12] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE source (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE hidden (id INT PRIMARY KEY, v INT)",
    "INSERT INTO held VALUES (1, 10), (2, 20)",
    "INSERT INTO source VALUES (1, 100), (3, 300)",
    "INSERT INTO hidden VALUES (9, 9)",
    "GRANT CONNECT ON DATABASE postgres TO with_reader",
    "GRANT USAGE ON SCHEMA public TO with_reader",
    "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE held TO with_reader",
    "CREATE TABLE log (id INT PRIMARY KEY, v INT)",
    "INSERT INTO log VALUES (2, 1002)",
    "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE log TO with_reader",
];

/// Statements that read `source` under a `WITH` name, with their rows.
const READS_SOURCE: [(&str, &[&[&str]]); 17] = [
    (
        "WITH s AS (SELECT id, v FROM source) SELECT * FROM s ORDER BY id",
        &[&["1", "100"], &["3", "300"]],
    ),
    (
        "WITH s AS (SELECT id, v FROM source) \
         SELECT held.id, s.v FROM held JOIN s ON s.id = held.id",
        &[&["1", "100"]],
    ),
    (
        "WITH s AS (SELECT id + 10 AS id, v FROM source) INSERT INTO held SELECT id, v FROM s",
        &[],
    ),
    (
        "WITH a AS (SELECT id, v FROM source), b AS (SELECT * FROM a) \
         SELECT v FROM b WHERE id = 3",
        &[&["300"]],
    ),
    (
        "WITH a AS (WITH i AS (SELECT v FROM source WHERE id = 1) SELECT * FROM i) \
         SELECT v FROM a",
        &[&["100"]],
    ),
    (
        "SELECT v FROM (WITH s AS (SELECT v FROM source WHERE id = 1) SELECT * FROM s) d",
        &[&["100"]],
    ),
    (
        "SELECT id FROM held WHERE id IN (WITH s AS (SELECT id FROM source) SELECT id FROM s)",
        &[&["1"]],
    ),
    (
        "WITH s AS (SELECT id FROM source) \
         SELECT id FROM held WHERE EXISTS (SELECT 1 FROM s WHERE s.id = held.id)",
        &[&["1"]],
    ),
    (
        "WITH s AS (SELECT v FROM source) SELECT (SELECT (SELECT max(v) FROM s))",
        &[&["300"]],
    ),
    (
        "WITH s AS (SELECT v FROM source WHERE id = 1) \
         SELECT v FROM s UNION ALL SELECT v FROM s",
        &[&["100"], &["100"]],
    ),
    (
        "WITH RECURSIVE r(n) AS (SELECT id FROM source WHERE id = 1 \
         UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r ORDER BY n",
        &[&["1"], &["2"], &["3"]],
    ),
    (
        "WITH s AS (SELECT id, v FROM source) \
         UPDATE held SET v = s.v FROM s WHERE s.id = held.id RETURNING held.v",
        &[&["100"]],
    ),
    (
        "WITH s AS (SELECT v FROM source) \
         UPDATE held SET v = (SELECT max(v) FROM s) WHERE id = 1 RETURNING v",
        &[&["300"]],
    ),
    (
        "WITH s AS (SELECT id FROM source) \
         DELETE FROM held USING s WHERE held.id = s.id RETURNING held.id",
        &[&["1"]],
    ),
    (
        "WITH s AS (SELECT id FROM source) \
         DELETE FROM held WHERE id IN (SELECT id FROM s) RETURNING id",
        &[&["1"]],
    ),
    (
        "WITH s AS (SELECT id, v FROM source WHERE id = 1) \
         MERGE INTO held USING s ON held.id = s.id \
         WHEN MATCHED THEN UPDATE SET v = s.v RETURNING held.v",
        &[&["100"]],
    ),
    (
        "WITH a AS (SELECT id, v FROM source), b AS (SELECT * FROM a) \
         INSERT INTO held SELECT id + 10, v FROM b RETURNING id",
        &[&["11"], &["13"]],
    ),
];

/// Statements on `held` alone, which need no privilege on `source`.
const READS_HELD: [(&str, &[&[&str]]); 5] = [
    (
        "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) \
         SELECT * FROM r",
        &[&["1"], &["2"], &["3"]],
    ),
    (
        "WITH b AS (UPDATE held SET v = v + 1 WHERE id = 1 RETURNING v) SELECT v FROM b",
        &[&["11"]],
    ),
    // The query hides a table the role may not read.
    (
        "WITH hidden AS (SELECT 1 AS v) SELECT v FROM hidden",
        &[&["1"]],
    ),
    // The target is the table, the source is the query of the same name.
    (
        "WITH held AS (SELECT 3 AS id, 30 AS v) \
         INSERT INTO held SELECT id, v FROM held RETURNING id",
        &[&["3"]],
    ),
    (
        "WITH \"Hidden\" AS (SELECT 1 AS v) SELECT v FROM \"Hidden\"",
        &[&["1"]],
    ),
];

/// Statements that read or write `hidden` although a `WITH` query has that name.
const READS_HIDDEN: [&str; 17] = [
    // The body does not see its own name, or a later one.
    "WITH hidden AS (SELECT * FROM hidden) SELECT * FROM hidden",
    "WITH a AS (SELECT * FROM hidden), hidden AS (SELECT 1 AS v) SELECT * FROM a",
    // The name is out of scope.
    "SELECT (SELECT v FROM (WITH hidden AS (SELECT 1 AS v) SELECT v FROM hidden) d), v \
     FROM hidden",
    "SELECT h.v FROM (WITH hidden AS (SELECT 1 AS v) SELECT v FROM hidden) d, hidden h",
    "WITH a AS (WITH hidden AS (SELECT 1 AS v) SELECT v FROM hidden) SELECT v FROM hidden",
    // A qualified or differently spelled name is a table.
    "WITH hidden AS (SELECT 1 AS v) SELECT v FROM public.hidden",
    "WITH \"Hidden\" AS (SELECT 1 AS v) SELECT v FROM hidden",
    // Bodies and the queries beside the name are checked.
    "WITH s AS (SELECT v FROM hidden) SELECT v FROM s",
    "WITH s AS (SELECT 1 AS v) SELECT (SELECT max(v) FROM hidden) FROM s",
    "WITH b AS (INSERT INTO held SELECT * FROM hidden RETURNING id) SELECT * FROM b",
    "WITH b AS (UPDATE hidden SET v = 1 RETURNING v) SELECT v FROM b",
    // The target of a write is always the table.
    "WITH hidden AS (SELECT 1 AS id, 1 AS v) INSERT INTO hidden SELECT id, v FROM hidden",
    "WITH hidden AS (SELECT 1 AS v) UPDATE hidden SET v = 1",
    "WITH hidden AS (SELECT 1 AS id) DELETE FROM hidden",
    "WITH hidden AS (SELECT 1 AS id) MERGE INTO hidden USING held ON hidden.id = held.id \
     WHEN MATCHED THEN DELETE",
    // A function body does not see the names of its caller.
    "WITH hidden AS (SELECT 1 AS v) SELECT peek_hidden() FROM hidden",
    "WITH hidden AS (SELECT 1 AS v) DELETE FROM held WHERE id = peek_hidden()",
];

/// Data-modifying bodies, `ON CONFLICT` and `MERGE` read the `WITH` query,
/// not the table of the same name.
const HIDES_IN_NESTED_WRITES: [&str; 5] = [
    "WITH hidden AS (SELECT 1 AS id, 1 AS v), \
     b AS (INSERT INTO held SELECT id, v FROM hidden RETURNING id) SELECT * FROM b",
    "WITH hidden AS (SELECT 1 AS v) INSERT INTO held VALUES (1, 0) \
     ON CONFLICT (id) DO UPDATE SET v = (SELECT max(v) FROM hidden)",
    "WITH hidden AS (SELECT 1 AS v) MERGE INTO held USING source ON held.id = source.id \
     AND EXISTS (SELECT 1 FROM hidden) WHEN MATCHED THEN DELETE",
    "WITH hidden AS (SELECT 1 AS v) MERGE INTO held USING source ON held.id = source.id \
     WHEN MATCHED THEN UPDATE SET v = (SELECT max(v) FROM hidden)",
    "WITH hidden AS (SELECT 1 AS v) MERGE INTO held USING source ON held.id = source.id \
     WHEN MATCHED THEN DELETE RETURNING (SELECT max(v) FROM hidden)",
];

async fn prepare(fixture: &WireFixture, may_read_source: bool) -> WireSession {
    let mut admin = fixture.connect().await;
    let role = format!(
        "CREATE ROLE {ROLE} LOGIN PASSWORD '{}'",
        test_root_password()
    );
    admin.rows(&role).await;
    for sql in SETUP {
        admin.rows(sql).await;
    }
    admin
        .rows("CREATE FUNCTION peek_hidden() RETURNS INT AS '(SELECT max(v) FROM hidden)'")
        .await;
    if may_read_source {
        admin
            .rows("GRANT SELECT ON TABLE source TO with_reader")
            .await;
    }
    fixture.connect_as(ROLE, test_root_password()).await
}

/// Runs `sql` in a transaction that is rolled back.
async fn outcome(role: &mut WireSession, sql: &str) -> (Option<String>, Rows) {
    role.rows("BEGIN").await;
    let frames = role.frames(sql).await;
    role.rows("ROLLBACK").await;
    (wire::error_code(&frames), wire::data_rows(&frames))
}

/// Runs each statement as the role.
fn outcomes<Sql: AsRef<str>>(
    may_read_source: bool,
    statements: Vec<Sql>,
) -> Vec<(Sql, (Option<String>, Rows))> {
    with_wire_fixture(|fixture| async move {
        let mut role = prepare(&fixture, may_read_source).await;
        let mut outcomes = Vec::new();
        for sql in statements {
            let result = outcome(&mut role, sql.as_ref()).await;
            outcomes.push((sql, result));
        }
        outcomes
    })
}

fn succeeded(cases: &[(&'static str, &[&[&str]])]) -> Vec<(&'static str, (Option<String>, Rows))> {
    cases
        .iter()
        .map(|(sql, rows)| {
            let rows = rows
                .iter()
                .map(|row| row.iter().map(|value| Some((*value).to_owned())).collect())
                .collect();
            (*sql, (None, rows))
        })
        .collect()
}

fn refused(statements: &[&'static str]) -> Vec<(&'static str, (Option<String>, Rows))> {
    statements
        .iter()
        .map(|sql| (*sql, (Some("42501".to_owned()), Rows::new())))
        .collect()
}

#[test]
fn should_run_with_queries_for_a_role_with_the_needed_privileges() {
    // Arrange
    let cases = [&READS_SOURCE[..], &READS_HELD[..]].concat();
    let expected = succeeded(&cases);
    let statements = cases.iter().map(|(sql, _)| *sql).collect();

    // Act
    let actual = outcomes(true, statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_refuse_with_queries_over_a_table_the_role_may_not_read() {
    // Arrange
    let statements = READS_SOURCE.map(|(sql, _)| sql);
    let expected = refused(&statements);

    // Act
    let actual = outcomes(false, statements.to_vec());

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_check_the_table_where_a_with_name_is_out_of_scope() {
    // Arrange
    let expected = refused(&READS_HIDDEN);

    // Act
    let actual = outcomes(true, READS_HIDDEN.to_vec());

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_need_no_privilege_for_a_with_name_in_nested_writes() {
    // Arrange
    let done = (None, Rows::new());
    let results = [
        (Some("23505".to_owned()), Rows::new()),
        done.clone(),
        done.clone(),
        done,
        (None, vec![vec![Some("1".to_owned())]]),
    ];
    let expected: Vec<_> = HIDES_IN_NESTED_WRITES.into_iter().zip(results).collect();

    // Act
    let actual = outcomes(true, HIDES_IN_NESTED_WRITES.to_vec());

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_check_the_table_a_body_reads_under_a_later_name() {
    // Arrange
    let statements = [
        "WITH u AS (UPDATE held SET v = (SELECT max(v) FROM hidden) WHERE id = 1 RETURNING v), \
         hidden AS (SELECT 5 AS v) SELECT * FROM u",
    ];
    let expected = refused(&statements);

    // Act
    let actual = outcomes(true, statements.to_vec());

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_refuse_a_data_modifying_query_without_its_write_privilege() {
    // Arrange
    let sql = "WITH b AS (UPDATE held SET v = v + 1 WHERE id = 1 RETURNING v) SELECT v FROM b";
    let expected = (Some("42501".to_owned()), Rows::new());

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut role = prepare(&fixture, true).await;
        fixture
            .connect()
            .await
            .rows("REVOKE UPDATE ON TABLE held FROM with_reader")
            .await;
        outcome(&mut role, sql).await
    });

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_run_a_prepared_with_query_for_a_role() {
    // Arrange
    let sql = "WITH s AS (SELECT id, v FROM source) SELECT v FROM s WHERE id = $1::int";
    let expected = vec![vec![Some("300".to_owned())]];

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut role = prepare(&fixture, true).await;
        role.extended_rows(sql, &["3"]).await
    });

    // Assert
    assert_eq!(actual, expected);
}

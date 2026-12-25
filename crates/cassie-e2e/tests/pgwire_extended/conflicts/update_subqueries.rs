//! A subquery of `ON CONFLICT DO UPDATE` reads the row being updated and the
//! proposed one as `excluded` (#2140). The expected values are those of
//! PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const SETUP: [&str; 6] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE scale (k INT PRIMARY KEY, w INT)",
    "CREATE TABLE w (id INT PRIMARY KEY, v INT)",
    "INSERT INTO src VALUES (1, 100), (2, 200)",
    "INSERT INTO scale VALUES (10, 7), (20, 8), (0, 9), (1, 11)",
];

/// Each statement and the rows of `held` after it, which begins with
/// `(1, 10), (2, 20)`.
const ONE_ROW: [(&str, &str); 8] = [
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v FROM src WHERE src.id = held.id)",
        "1=100 2=20",
    ),
    (
        "INSERT INTO held VALUES (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v FROM src WHERE src.id = excluded.id)",
        "1=10 2=200",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT scale.w FROM scale WHERE scale.k = held.v)",
        "1=7 2=20",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT scale.w FROM scale WHERE scale.k = EXCLUDED.v)",
        "1=9 2=20",
    ),
    (
        "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = (SELECT excluded.v)",
        "1=5 2=20",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v FROM src WHERE src.id = held.id + 100)",
        "1= 2=20",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT src.v FROM src WHERE src.id = held.id)",
        "1=100 2=20",
    ),
    (
        "INSERT INTO held AS h VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT count(*) FROM src WHERE src.v <= h.v * 10 + excluded.v)",
        "1=1 2=2",
    ),
];

/// Like `ONE_ROW`, for several rows, for `WHERE`, for nested subqueries and
/// for a `WITH` query.
const EVERY_ROW: [(&str, &str); 7] = [
    (
        "INSERT INTO held VALUES (1, 0), (2, 0), (3, 30) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v FROM src WHERE src.id = held.id) + excluded.v",
        "1=100 2=200 3=30",
    ),
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = held.v + (SELECT max(src.v) FROM src WHERE src.id <= held.id) \
         WHERE held.id IN (SELECT src.id FROM src WHERE src.v = held.v * 10)",
        "1=110 2=220",
    ),
    (
        "INSERT INTO held VALUES (1, 1), (2, 2) ON CONFLICT (id) DO UPDATE SET v = excluded.v \
         WHERE (SELECT src.v FROM src WHERE src.id = excluded.id) = 200",
        "1=10 2=2",
    ),
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v FROM src WHERE src.id = held.id \
         AND EXISTS (SELECT 1 FROM scale WHERE scale.k = held.v))",
        "1=100 2=200",
    ),
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v + (SELECT scale.w FROM scale WHERE scale.k = excluded.v) \
         FROM src WHERE src.id = held.id)",
        "1=109 2=209",
    ),
    (
        "WITH c AS (SELECT id, v FROM src) INSERT INTO held VALUES (1, 0), (2, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT c.v FROM c WHERE c.id = held.id)",
        "1=100 2=200",
    ),
    (
        "WITH w AS (SELECT id, v FROM src) INSERT INTO held VALUES (1, 0), (2, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT w.v FROM w WHERE w.id = excluded.id) \
         WHERE EXISTS (SELECT 1 FROM w WHERE w.id = held.id)",
        "1=100 2=200",
    ),
];

/// A subquery that takes nothing from the row runs once for the statement, so
/// both rows get what it returned first. Each statement uses its own sequence:
/// the rows of `held` and the next value of the sequence after it (#2222).
const ONCE: [(&str, &str, &str, &str); 4] = [
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (WITH x AS (SELECT nextval('q1') AS n) SELECT n FROM x)",
        "1=1 2=1",
        "SELECT nextval('q1')",
        "2",
    ),
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT nextval('q2')) + (SELECT nextval('q2')) * 100",
        "1=201 2=201",
        "SELECT nextval('q2')",
        "3",
    ),
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT nextval('q3'))",
        "1=1 2=1",
        "SELECT nextval('q3')",
        "2",
    ),
    (
        "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
         SET v = 7 WHERE held.id < (SELECT nextval('q4') + 1)",
        "1=7 2=20",
        "SELECT nextval('q4')",
        "2",
    ),
];

/// Statements PostgreSQL refuses, with its error code.
const REFUSED: [(&str, &str); 5] = [
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT w FROM scale WHERE k = v)",
        "42702",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT w FROM scale WHERE scale.k = (SELECT v))",
        "42702",
    ),
    (
        "INSERT INTO held AS h VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT w FROM scale WHERE k = held.v)",
        "42P01",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = (SELECT src.v FROM src)",
        "21000",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT src.v FROM src WHERE src.id >= held.id)",
        "21000",
    ),
];

/// `SET (...) = (SELECT ...)` and the rows of `held` after it, or PostgreSQL's
/// error code.
const ROW_ASSIGNMENTS: [(&str, &str); 8] = [
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET (v) = (SELECT v)",
        "42702",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT excluded.v WHERE v > 1)",
        "42702",
    ),
    (
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET (id, v) = (SELECT held.id, v + 1)",
        "42702",
    ),
    (
        "INSERT INTO held AS h VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET (v) = (SELECT v)",
        "42702",
    ),
    (
        "INSERT INTO held AS h VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET (v) = (SELECT held.v)",
        "42P01",
    ),
    (
        "INSERT INTO held AS h VALUES (1, 5) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT h.v + excluded.v)",
        "1=15 2=20",
    ),
    (
        "INSERT INTO held VALUES (1, 5), (2, 6) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT held.v + excluded.v)",
        "1=15 2=26",
    ),
    (
        "INSERT INTO held VALUES (1, 5), (2, 6) ON CONFLICT (id) DO UPDATE \
         SET (v) = (SELECT v FROM src WHERE id = 1)",
        "1=100 2=100",
    ),
];

#[test]
fn should_read_the_updated_row_in_a_conflict_subquery() {
    // Arrange
    let expected = ONE_ROW.map(|(sql, held)| (sql, held.to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, _) in ONE_ROW {
            outcomes.push((sql, held_after(&mut session, sql).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_run_a_conflict_subquery_for_every_conflicting_row() {
    // Arrange
    let expected = EVERY_ROW.map(|(sql, held)| (sql, held.to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, _) in EVERY_ROW {
            outcomes.push((sql, held_after(&mut session, sql).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_run_an_uncorrelated_conflict_subquery_once_per_statement() {
    // Arrange
    let expected = ONCE.map(|(sql, held, _, next)| (sql, held.to_owned(), next.to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        for sequence in ["q1", "q2", "q3", "q4"] {
            session.rows(&format!("CREATE SEQUENCE {sequence}")).await;
        }
        let mut outcomes = Vec::new();
        for (sql, _, next, _) in ONCE {
            let held = held_after(&mut session, sql).await;
            let value = session.rows(next).await.remove(0).remove(0);
            outcomes.push((sql, held, value.unwrap_or_default()));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_refuse_a_name_a_conflict_subquery_cannot_read() {
    // Arrange
    let expected = REFUSED.map(|(sql, code)| (sql, Some(code.to_owned()), "1=10 2=20".to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, _) in REFUSED {
            reset(&mut session).await;
            let error = wire::error_code(&session.frames(sql).await);
            outcomes.push((sql, error, held(&mut session).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_refuse_a_shared_name_in_a_row_assignment_of_a_conflict() {
    // Arrange
    let expected = ROW_ASSIGNMENTS.map(|(sql, held)| (sql, held.to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, _) in ROW_ASSIGNMENTS {
            outcomes.push((sql, held_after(&mut session, sql).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_bind_parameters_in_a_correlated_conflict_subquery() {
    // Arrange
    let sql = "INSERT INTO held VALUES (1, 0), (2, 0) ON CONFLICT (id) DO UPDATE \
               SET v = (SELECT src.v + $1 FROM src WHERE src.id = held.id) \
               WHERE EXISTS (SELECT 1 FROM src WHERE src.id = excluded.id AND src.v < $2)";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        reset(&mut session).await;
        session.described_rows(sql, &[23, 23], &["5", "150"]).await;
        held(&mut session).await
    });

    // Assert
    assert_eq!(outcome, "1=105 2=20");
}

async fn prepare(session: &mut WireSession) {
    for sql in SETUP {
        session.rows(sql).await;
    }
}

/// Gives `held` its two rows again.
async fn reset(session: &mut WireSession) {
    session.rows("DELETE FROM held").await;
    session
        .rows("INSERT INTO held VALUES (1, 10), (2, 20)")
        .await;
}

async fn held_after(session: &mut WireSession, sql: &str) -> String {
    reset(session).await;
    let frames = session.frames(sql).await;
    match wire::error_code(&frames) {
        Some(code) => code,
        None => held(session).await,
    }
}

/// The rows of `held` as `id=v`, with nothing for NULL.
async fn held(session: &mut WireSession) -> String {
    let rows: Rows = session.rows("SELECT id, v FROM held ORDER BY id").await;
    let rows = rows.into_iter().map(|row| {
        let cells = row.into_iter().map(Option::unwrap_or_default);
        cells.collect::<Vec<_>>().join("=")
    });
    rows.collect::<Vec<_>>().join(" ")
}

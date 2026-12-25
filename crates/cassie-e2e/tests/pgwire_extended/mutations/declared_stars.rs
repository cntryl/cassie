//! A prepared copy of `SELECT *` stores the declared columns, also by schema
//! and with parameters of undeclared types (#2347). The expected rows are those
//! of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

/// Queries with one parameter that give the one row `a, b`.
const SOURCES: [&str; 6] = [
    "SELECT * FROM g WHERE x = $1",
    "SELECT * FROM public.g WHERE g.x = $1",
    "SELECT q.* FROM app.v q WHERE q.x = $1",
    "SELECT * FROM (SELECT * FROM g WHERE x = $1) s",
    "WITH w AS (SELECT * FROM g WHERE x = $1) SELECT * FROM w",
    "SELECT * FROM g WHERE x = $1 UNION SELECT * FROM g",
];

async fn prepare(session: &mut WireSession) {
    for sql in [
        "CREATE SCHEMA app",
        "CREATE TABLE g (x TEXT, y TEXT)",
        "INSERT INTO g VALUES ('a', 'b')",
        "CREATE VIEW app.v AS SELECT * FROM public.g",
        "CREATE TABLE app.wide (x TEXT, y TEXT, z TEXT)",
    ] {
        session.rows(sql).await;
    }
}

fn copied() -> Rows {
    vec![vec![Some("a".to_owned()), Some("b".to_owned()), None]]
}

#[test]
fn should_store_the_declared_columns_of_a_prepared_star() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;

        // Act
        let mut stored = Vec::new();
        for source in SOURCES {
            let insert = format!("INSERT INTO app.wide {source}");
            session.extended_rows(&insert, &["a"]).await;
            stored.push((source, session.rows("SELECT x, y, z FROM app.wide").await));
            session.rows("DELETE FROM app.wide").await;
        }

        // Assert
        assert_eq!(stored, SOURCES.map(|source| (source, copied())).to_vec());
    });
}

#[test]
fn should_store_the_declared_columns_of_a_star_that_execute_runs() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        session
            .rows("PREPARE copy_g (TEXT) AS INSERT INTO app.wide SELECT * FROM g WHERE x = $1")
            .await;

        // Act
        session.rows("EXECUTE copy_g('a')").await;
        let stored = session.rows("SELECT x, y, z FROM app.wide").await;

        // Assert
        assert_eq!(stored, copied());
    });
}

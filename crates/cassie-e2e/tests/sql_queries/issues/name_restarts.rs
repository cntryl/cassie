//! Open issues about names and column lists that a restart must keep.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use crate::support_sql as support;

fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = support::new_local_cassie(path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

/// Runs `setup`, restarts the server and returns the rows of each query.
fn after_restart(label: &str, setup: &[&str], queries: &[&str]) -> Vec<Vec<Vec<Value>>> {
    let path = support::data_dir(label);
    let (cassie, session) = open(&path);
    for sql in setup {
        let _ = run(&cassie, &session, sql);
    }
    drop(session);
    drop(cassie);

    let (cassie, session) = open(&path);
    let rows = queries
        .iter()
        .map(|sql| run(&cassie, &session, sql))
        .collect();
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
    rows
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// Refs #2298.
#[test]
fn should_keep_objects_whose_name_has_a_space_after_a_restart() {
    // Arrange
    let setup = [
        r#"CREATE VIEW "v w" AS SELECT 1 AS id"#,
        r#"CREATE SEQUENCE "s q""#,
        r#"CREATE DOMAIN "d d" AS INT"#,
        r#"CREATE TYPE "e e" AS ENUM ('a')"#,
        r#"CREATE TABLE used (d "d d", e "e e")"#,
        "INSERT INTO used VALUES (4, 'a')",
    ];
    let queries = [
        r#"SELECT id FROM "v w""#,
        r#"SELECT nextval('"s q"')"#,
        "SELECT d, e FROM used",
    ];

    // Act
    let rows = after_restart("quoted-object-names-restart", &setup, &queries);

    // Assert
    assert_eq!(
        rows,
        [
            vec![vec![Value::Int64(1)]],
            vec![vec![Value::Int64(1)]],
            vec![vec![Value::Int64(4), text("a")]],
        ]
    );
}

/// Refs #2354.
#[test]
fn should_open_a_view_written_with_the_current_database_after_a_restart() {
    // Arrange
    let setup = [
        "CREATE SCHEMA app",
        "CREATE TABLE app.t (id INT PRIMARY KEY, w INT)",
        "INSERT INTO app.t VALUES (3, 1)",
        "CREATE VIEW app.seen AS SELECT postgres.app.t.w FROM postgres.app.t",
    ];

    // Act
    let rows = after_restart(
        "database-qualified-view-restart",
        &setup,
        &["SELECT w FROM app.seen"],
    );

    // Assert
    assert_eq!(rows, [vec![vec![Value::Int64(1)]]]);
}

/// Refs #2483.
#[test]
fn should_read_a_listed_view_over_a_using_join_after_a_restart() {
    // Arrange
    let setup = [
        "CREATE TABLE g (x TEXT, y TEXT)",
        "INSERT INTO g VALUES ('1', 'gy')",
        "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, z TEXT)",
        "INSERT INTO gi VALUES (7, '1', 'iz')",
        "CREATE VIEW listed (p, q, r, s) AS SELECT * FROM g JOIN gi USING (x)",
    ];

    // Act
    let rows = after_restart(
        "listed-using-view-restart",
        &setup,
        &["SELECT p, q, r, s FROM listed"],
    );

    // Assert
    assert_eq!(
        rows,
        [vec![vec![
            text("1"),
            text("gy"),
            Value::Int64(7),
            text("iz")
        ]]]
    );
}

//! `ALTER SCHEMA ... RENAME` reads, rewrites and stores only objects of the
//! database that is being changed (#2027).

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use super::support_sql as support;

const OTHER: &str = "analytics";

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

fn run_all(cassie: &Cassie, session: &CassieSession, statements: &[&str]) {
    for sql in statements {
        let _ = run(cassie, session, sql);
    }
}

fn session(cassie: &Cassie, database: &str) -> CassieSession {
    cassie.create_session("root", Some(database.to_string()))
}

fn start(path: &str) -> Cassie {
    let cassie = support::new_local_cassie(path).expect("open Cassie");
    cassie.startup().expect("startup");
    cassie
}

fn create_databases(cassie: &Cassie) {
    run_all(
        cassie,
        &session(cassie, "postgres"),
        &["CREATE DATABASE analytics"],
    );
}

fn ids(value: i64) -> Vec<Vec<Value>> {
    vec![vec![Value::Int64(value)]]
}

#[test]
fn should_leave_views_of_another_database_unchanged_by_a_schema_rename() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("schema-rename-other-database");
    let cassie = start(&path);
    create_databases(&cassie);
    for (database, id) in [(OTHER, 100), ("postgres", 1)] {
        let session = session(&cassie, database);
        run_all(
            &cassie,
            &session,
            &[
                "CREATE SCHEMA app",
                "CREATE TABLE app.t (id INT)",
                &format!("INSERT INTO app.t VALUES ({id})"),
                "CREATE VIEW app.v AS SELECT id FROM app.t",
            ],
        );
    }

    // Act
    run_all(
        &cassie,
        &session(&cassie, "postgres"),
        &["ALTER SCHEMA app RENAME TO app2"],
    );
    let renamed_before = run(
        &cassie,
        &session(&cassie, "postgres"),
        "SELECT id FROM app2.v",
    );
    let other_before = run(&cassie, &session(&cassie, OTHER), "SELECT id FROM app.v");
    drop(cassie);
    let cassie = start(&path);

    // Assert
    assert_eq!(renamed_before, ids(1));
    assert_eq!(other_before, ids(100));
    assert_eq!(
        run(
            &cassie,
            &session(&cassie, "postgres"),
            "SELECT id FROM app2.v"
        ),
        ids(1)
    );
    assert_eq!(
        run(&cassie, &session(&cassie, OTHER), "SELECT id FROM app.v"),
        ids(100)
    );
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rename_a_schema_despite_a_view_of_another_database_that_reads_its_namesake() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("memory instance");
    cassie.startup().expect("startup");
    create_databases(&cassie);
    let other = session(&cassie, OTHER);
    run_all(
        &cassie,
        &other,
        &[
            "CREATE SCHEMA app",
            "CREATE TABLE app.t (id INT)",
            "CREATE SCHEMA reports",
            "CREATE VIEW reports.w AS SELECT id FROM app.t",
        ],
    );
    let postgres = session(&cassie, "postgres");
    run_all(
        &cassie,
        &postgres,
        &["CREATE SCHEMA app", "CREATE TABLE app.u (name TEXT)"],
    );

    // Act
    let renamed = cassie.execute_sql(&postgres, "ALTER SCHEMA app RENAME TO app2", vec![]);

    // Assert
    assert!(renamed.is_ok(), "rename refused: {renamed:?}");
    assert_eq!(
        run(&cassie, &other, "SELECT id FROM reports.w"),
        Vec::<Vec<Value>>::new()
    );
}

#[test]
fn should_keep_functions_defaults_of_another_database_after_a_schema_rename() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("memory instance");
    cassie.startup().expect("startup");
    create_databases(&cassie);
    let other = session(&cassie, OTHER);
    let postgres = session(&cassie, "postgres");
    run_all(
        &cassie,
        &other,
        &[
            "CREATE SCHEMA app",
            "CREATE SEQUENCE app.s START 100",
            "CREATE TABLE app.t (id INT DEFAULT nextval('app.s'), n INT)",
            "CREATE FUNCTION app.one() RETURNS INT AS 'SELECT 1' LANGUAGE sql",
        ],
    );
    run_all(
        &cassie,
        &postgres,
        &["CREATE SCHEMA app", "CREATE SEQUENCE app.s START 1"],
    );

    // Act
    run_all(&cassie, &postgres, &["ALTER SCHEMA app RENAME TO app2"]);

    // Assert
    assert_eq!(run(&cassie, &other, "SELECT app.one()"), ids(1));
    run_all(&cassie, &other, &["INSERT INTO app.t (n) VALUES (1)"]);
    assert_eq!(run(&cassie, &other, "SELECT id FROM app.t"), ids(100));
}

#[test]
fn should_ignore_a_view_copy_that_an_earlier_build_stored_in_another_database() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("stray-view-copy");
    let cassie = start(&path);
    create_databases(&cassie);
    let other = session(&cassie, OTHER);
    run_all(
        &cassie,
        &other,
        &[
            "CREATE SCHEMA app",
            "CREATE TABLE app.t (id INT)",
            "INSERT INTO app.t VALUES (100)",
            "CREATE VIEW app.v AS SELECT id FROM app.t",
        ],
    );
    run_all(
        &cassie,
        &session(&cassie, "postgres"),
        &["CREATE SCHEMA elsewhere"],
    );
    // An earlier build rewrote the view while renaming a schema of `postgres`
    // and stored the copy there, under the view's own name.
    let mut stray = cassie
        .midge
        .get_view("analytics.app.v")
        .expect("read view")
        .expect("view");
    stray.query = "SELECT id FROM app2.t".to_string();
    cassie
        .midge
        .rename_namespace_metadata(
            "postgres.elsewhere",
            "postgres.renamed",
            &[],
            &[("analytics.app.v".to_string(), stray)],
        )
        .expect("store the stray copy");
    drop(cassie);

    // Act
    let cassie = start(&path);

    // Assert
    assert_eq!(
        run(&cassie, &session(&cassie, OTHER), "SELECT id FROM app.v"),
        ids(100)
    );
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

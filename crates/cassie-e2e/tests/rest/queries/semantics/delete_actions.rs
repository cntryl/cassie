//! A document delete and its referential actions are one write.

use super::documents;
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

fn server(database: &str, setup: &[&str]) -> (Cassie, CassieSession) {
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    if database != cassie.default_database() {
        let owner = cassie.create_session("root", None);
        execute(&cassie, &owner, &format!("CREATE DATABASE {database}"));
    }
    let session = cassie.create_session("root", Some(database.to_owned()));
    for sql in setup {
        execute(&cassie, &session, sql);
    }
    (cassie, session)
}

fn execute(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie.execute_sql(session, sql, Vec::new()).expect(sql);
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, Vec::new())
        .expect(sql)
        .rows()
        .to_vec()
}

/// The document id of the only row of `table`.
fn only_document(cassie: &Cassie, table: &str) -> String {
    let documents = cassie.midge.scan_documents(table).expect("scan");
    assert_eq!(documents.len(), 1, "{table}");
    documents.into_iter().next().expect("row").id
}

/// Refs #2886.
#[test]
fn should_keep_every_row_when_a_rest_delete_fails_in_a_referential_action() {
    // Arrange
    let (cassie, session) = server(
        "postgres",
        &[
            "CREATE TABLE p (id INT PRIMARY KEY)",
            "CREATE TABLE a_items (id INT PRIMARY KEY, pid INT REFERENCES p(id) ON DELETE CASCADE)",
            "CREATE TABLE b_notes (id INT PRIMARY KEY, \
             pid INT NOT NULL REFERENCES p(id) ON DELETE SET NULL)",
            "INSERT INTO p VALUES (1)",
            "INSERT INTO a_items VALUES (10, 1)",
            "INSERT INTO b_notes VALUES (20, 1)",
        ],
    );
    let parent = only_document(&cassie, "postgres.public.p");

    // Act
    let deleted = documents::delete(&cassie, "postgres.public.p", &parent);

    // Assert
    assert!(deleted.is_err(), "b_notes.pid cannot become NULL");
    let stored = [
        "SELECT id FROM p",
        "SELECT id, pid FROM a_items",
        "SELECT id, pid FROM b_notes",
    ]
    .map(|sql| rows(&cassie, &session, sql));
    let integers = |values: &[i64]| -> Vec<Vec<Value>> {
        vec![values.iter().copied().map(Value::Int64).collect()]
    };
    assert_eq!(
        stored,
        [integers(&[1]), integers(&[10, 1]), integers(&[20, 1])]
    );
}

const DIAMOND: [&str; 6] = [
    "CREATE TABLE tenant (id INT PRIMARY KEY)",
    "CREATE TABLE users (id INT PRIMARY KEY, tenant_id INT REFERENCES tenant(id) ON DELETE CASCADE)",
    "CREATE TABLE orders (id INT PRIMARY KEY, \
     tenant_id INT REFERENCES tenant(id) ON DELETE CASCADE, user_id INT REFERENCES users(id))",
    "INSERT INTO tenant VALUES (1)",
    "INSERT INTO users VALUES (10, 1)",
    "INSERT INTO orders VALUES (100, 1, 10)",
];

fn rows_of_diamond(cassie: &Cassie, session: &CassieSession) -> usize {
    ["tenant", "users", "orders"]
        .iter()
        .map(|table| rows(cassie, session, &format!("SELECT id FROM {table}")).len())
        .sum()
}

/// Refs #2886. The orders refer to the users with NO ACTION, and both go.
#[test]
fn should_delete_a_diamond_of_cascades_over_rest() {
    // Arrange
    let (by_sql, sql_session) = server("postgres", &DIAMOND);
    let (by_rest, rest_session) = server("postgres", &DIAMOND);
    let tenant = only_document(&by_rest, "postgres.public.tenant");

    // Act
    let sql = by_sql.execute_sql(&sql_session, "DELETE FROM tenant WHERE id = 1", Vec::new());
    let rest = documents::delete(&by_rest, "postgres.public.tenant", &tenant);

    // Assert
    assert!(sql.is_ok(), "{:?}", sql.err());
    assert_eq!(
        rest.expect("REST delete")["deleted"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(rows_of_diamond(&by_sql, &sql_session), 0);
    assert_eq!(rows_of_diamond(&by_rest, &rest_session), 0);
}

/// Refs #2886. The write must belong to the database of the document.
#[test]
fn should_delete_a_diamond_of_cascades_in_another_database_over_rest() {
    // Arrange
    let (cassie, session) = server("analytics", &DIAMOND);
    let tenant = only_document(&cassie, "analytics.public.tenant");

    // Act
    let deleted = documents::delete(&cassie, "analytics.public.tenant", &tenant);

    // Assert
    assert_eq!(
        deleted.expect("REST delete")["deleted"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(rows_of_diamond(&cassie, &session), 0);
}

/// Refs #2879.
#[test]
fn should_report_the_delete_of_a_document_in_a_circle_of_cascades_over_rest() {
    // Arrange
    let (cassie, session) = server(
        "postgres",
        &[
            "CREATE TABLE ring (id INT PRIMARY KEY, next INT)",
            "INSERT INTO ring VALUES (1, 2), (2, 1)",
            "ALTER TABLE ring ADD FOREIGN KEY (next) REFERENCES ring (id) ON DELETE CASCADE",
        ],
    );
    let documents = cassie.midge.scan_documents("postgres.public.ring");
    let first = documents.expect("scan").swap_remove(0).id;

    // Act
    let deleted = documents::delete(&cassie, "postgres.public.ring", &first);

    // Assert
    assert_eq!(
        deleted.expect("REST delete")["deleted"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        rows(&cassie, &session, "SELECT id FROM ring"),
        [] as [Vec<Value>; 0]
    );
}

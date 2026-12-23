use super::support_sql as support;
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = support::new_local_cassie(path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement should succeed: {sql}: {error}"));
}

#[test]
fn should_keep_a_renamed_expression_index_after_restart() {
    // Arrange
    let path = support::data_dir("index-column-rename-restart");
    let (cassie, session) = open(&path);
    for sql in [
        "CREATE TABLE mc (id INT, \"Mail\" TEXT)",
        "CREATE UNIQUE INDEX mc_u ON mc (lower(\"Mail\"))",
        "INSERT INTO mc VALUES (1, 'A@x')",
        "ALTER TABLE mc RENAME COLUMN \"Mail\" TO \"eMail\"",
    ] {
        run(&cassie, &session, sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let duplicate = cassie.execute_sql(&session, "INSERT INTO mc VALUES (2, 'a@x')", vec![]);
    let found = cassie
        .execute_sql(
            &session,
            "SELECT id FROM mc WHERE lower(\"eMail\") = 'a@x'",
            vec![],
        )
        .expect("read through the index");

    // Assert
    assert_eq!(
        duplicate.expect_err("duplicate after restart").sql_state(),
        "23505"
    );
    assert_eq!(found.rows().to_vec(), vec![vec![Value::Int64(1)]]);
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

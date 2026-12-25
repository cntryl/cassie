use cassie_test_support::support_sql;

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

const TABLE: &str = "expression_index_upsert_rows";
const ROW_COUNT: usize = 512;

fn start(label: &str) -> (Cassie, CassieSession, String) {
    let path = support_sql::data_dir(label);
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            &format!("CREATE TABLE {TABLE} (id INT, email TEXT)"),
            vec![],
        )
        .expect("create table");
    (cassie, session, path)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement should succeed: {sql}: {error}"));
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .expect("query rows")
        .rows()
        .to_vec()
}

fn seed_expression_index(cassie: &Cassie, session: &CassieSession, row_count: usize) {
    let documents = (0..row_count)
        .map(|index| {
            (
                Some(format!("row-{index:04}")),
                serde_json::json!({
                    "id": index,
                    "email": format!("user-{index:04}@example.com")
                }),
            )
        })
        .collect();
    cassie
        .midge
        .put_fresh_documents(TABLE, documents)
        .expect("seed table rows");
    run(
        cassie,
        session,
        &format!("CREATE UNIQUE INDEX expression_index_upsert_lower ON {TABLE} ((lower(email)))"),
    );
}

fn cleanup(cassie: Cassie, path: String) {
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_name_expression_unique_index_violations_as_sql() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE u (e TEXT)",
        "CREATE UNIQUE INDEX ue ON u (lower(e))",
        "INSERT INTO u VALUES ('A')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }

    // Act
    let error = cassie
        .execute_sql(&session, "INSERT INTO u VALUES ('a')", vec![])
        .expect_err("expression index duplicate");

    // Assert
    let descriptor = error.descriptor();
    assert_eq!(descriptor.sql_state, "23505");
    assert_eq!(descriptor.constraint.as_deref(), Some("ue"));
    assert_eq!(descriptor.column, None);
    match error {
        cassie::CassieError::Diagnostic(diagnostic) => {
            assert_eq!(
                diagnostic.detail.as_deref(),
                Some("Key (lower(e))=(a) already exists.")
            );
        }
        other => panic!("expression index must return a structured diagnostic: {other:?}"),
    }
}

include!("expression_index_upsert/contracts/semantics.rs");

include!("expression_index_upsert/contracts/transactions.rs");

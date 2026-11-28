use super::arbiter;
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::sql::ast::QueryStatement;

fn fixture() -> (Cassie, crate::app::CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
        .expect("memory fixture");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("upsert_arbiter", None);
    (cassie, session)
}

fn targetless_arbiter(cassie: &Cassie, table: &str) -> Option<String> {
    let parsed = crate::sql::parse_statement(&format!(
        "INSERT INTO {table} VALUES (1) ON CONFLICT DO NOTHING"
    ))
    .expect("parse targetless DO NOTHING");
    let QueryStatement::Insert(statement) = parsed.statement else {
        panic!("expected INSERT statement");
    };
    arbiter(cassie, &statement)
}

#[test]
fn should_select_targetless_do_nothing_for_one_supported_primary_key() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE one_pk_arbiter (id INT PRIMARY KEY)",
            Vec::new(),
        )
        .expect("create one-primary-key table");

    // Act
    let selected = targetless_arbiter(&cassie, "one_pk_arbiter");

    // Assert
    assert_eq!(selected.as_deref(), Some("id"));
}

#[test]
fn should_reject_targetless_do_nothing_with_multiple_or_unsupported_unique_arbiters() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE multiple_arbiter (id INT PRIMARY KEY, token TEXT UNIQUE)",
        "CREATE TABLE partial_arbiter (id INT PRIMARY KEY, token TEXT)",
        "CREATE UNIQUE INDEX partial_token_idx ON partial_arbiter(token) WHERE token IS NOT NULL",
        "CREATE TABLE composite_arbiter (id INT, token TEXT, PRIMARY KEY (id, token))",
    ] {
        cassie
            .execute_sql(&session, sql, Vec::new())
            .expect("create arbitration shape");
    }

    // Act
    let multiple = targetless_arbiter(&cassie, "multiple_arbiter");
    let partial = targetless_arbiter(&cassie, "partial_arbiter");
    let composite = targetless_arbiter(&cassie, "composite_arbiter");

    // Assert
    assert_eq!(multiple, None);
    assert_eq!(partial, None);
    assert_eq!(composite, None);
}

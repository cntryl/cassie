use super::arbiter;
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::sql::ast::QueryStatement;

fn fixture() -> (Cassie, crate::app::CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("upsert_arbiter", None);
    (cassie, session)
}

fn targetless_arbiter(cassie: &Cassie, table: &str) -> Option<Vec<String>> {
    let parsed = crate::sql::parse_statement(&format!(
        "INSERT INTO {table} VALUES (1) ON CONFLICT DO NOTHING"
    ))
    .expect("parse targetless DO NOTHING");
    let QueryStatement::Insert(statement) = parsed.statement else {
        panic!("expected INSERT statement");
    };
    arbiter(cassie, &statement)
}

fn sql_arbiter(cassie: &Cassie, sql: &str) -> Option<Vec<String>> {
    let parsed = crate::sql::parse_statement(sql).expect("parse upsert");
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
    assert_eq!(selected, Some(vec!["id".to_owned()]));
}

#[test]
fn should_reject_targetless_do_nothing_with_multiple_or_unsupported_unique_arbiters() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE multiple_arbiter (id INT PRIMARY KEY, token TEXT UNIQUE)",
        "CREATE TABLE partial_arbiter (id INT PRIMARY KEY, token TEXT)",
        "CREATE UNIQUE INDEX partial_token_idx ON partial_arbiter(token) WHERE token IS NOT NULL",
        "CREATE TABLE composite_partial_arbiter (id INT, token TEXT, PRIMARY KEY (id, token))",
        "CREATE UNIQUE INDEX composite_partial_idx ON composite_partial_arbiter(id, token) WHERE id > 0",
    ] {
        cassie
            .execute_sql(&session, sql, Vec::new())
            .expect("create arbitration shape");
    }

    // Act
    let multiple = targetless_arbiter(&cassie, "multiple_arbiter");
    let partial = targetless_arbiter(&cassie, "partial_arbiter");
    let composite = targetless_arbiter(&cassie, "composite_partial_arbiter");

    // Assert
    assert_eq!(multiple, None);
    assert_eq!(partial, None);
    assert_eq!(composite, None);
}

#[test]
fn should_select_composite_primary_key_for_targeted_arbiter() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE composite_claims (owner_id UUID, claim_key TEXT, value INT, PRIMARY KEY (owner_id, claim_key))",
            Vec::new(),
        )
        .expect("create composite-key table");
    let insert =
        "INSERT INTO composite_claims VALUES ('00000000-0000-0000-0000-000000000001', 'job', 1)";

    // Act
    let targeted = sql_arbiter(
        &cassie,
        &format!("{insert} ON CONFLICT (claim_key, owner_id) DO NOTHING"),
    );
    let update = sql_arbiter(
        &cassie,
        &format!("{insert} ON CONFLICT (owner_id, claim_key) DO UPDATE SET value = excluded.value"),
    );

    // Assert
    let expected = Some(vec!["claim_key".to_owned(), "owner_id".to_owned()]);
    assert_eq!(targeted, expected);
    assert_eq!(update.map(|fields| Vec::len(&fields)), Some(2));
}

#[test]
fn should_select_composite_primary_key_for_targetless_arbiter() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE composite_claims (owner_id UUID, claim_key TEXT, value INT, PRIMARY KEY (owner_id, claim_key))",
            Vec::new(),
        )
        .expect("create composite-key table");
    let insert =
        "INSERT INTO composite_claims VALUES ('00000000-0000-0000-0000-000000000001', 'job', 1)";

    // Act
    let targetless = sql_arbiter(&cassie, &format!("{insert} ON CONFLICT DO NOTHING"));

    // Assert
    assert_eq!(targetless.map(|fields| Vec::len(&fields)), Some(2));
}

#[test]
fn should_reject_composite_arbiter_for_partial_target_or_updated_key_column() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE composite_reject (owner_id UUID, claim_key TEXT, value INT, PRIMARY KEY (owner_id, claim_key))",
            Vec::new(),
        )
        .expect("create composite-key table");
    let insert =
        "INSERT INTO composite_reject VALUES ('00000000-0000-0000-0000-000000000001', 'job', 1)";

    // Act
    let subset = sql_arbiter(
        &cassie,
        &format!("{insert} ON CONFLICT (owner_id) DO NOTHING"),
    );
    let updated_key = sql_arbiter(
        &cassie,
        &format!("{insert} ON CONFLICT (owner_id, claim_key) DO UPDATE SET claim_key = 'x'"),
    );

    // Assert
    assert_eq!(subset, None);
    assert_eq!(updated_key, None);
}

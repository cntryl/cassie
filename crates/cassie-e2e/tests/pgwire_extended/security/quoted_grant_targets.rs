//! `GRANT` and `REVOKE` act on the table with the exact quoted name (#2115).

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture, WireSession};

const ROLE: &str = "quoted_grantee";

/// Tables as written in SQL; several differ only in case or in how they split.
const TABLES: [&str; 12] = [
    "orders",
    "\"Orders\"",
    "app.orders",
    "app.\"Orders\"",
    "app.\"Held Rows\"",
    "\"Only Me\"",
    "\"a.b\"",
    "a.b",
    "app.\"a.b\"",
    "\"we\"\"ird\"",
    "\"App\".\"Mixed\"",
    "\"App\".mixed",
];

async fn prepare(fixture: &WireFixture) -> (WireSession, WireSession) {
    let mut admin = fixture.connect().await;
    let role = format!(
        "CREATE ROLE {ROLE} LOGIN PASSWORD '{}'",
        test_root_password()
    );
    admin.rows(&role).await;
    for sql in [
        "CREATE SCHEMA app",
        "CREATE SCHEMA \"App\"",
        "CREATE SCHEMA a",
        "GRANT CONNECT ON DATABASE postgres TO quoted_grantee",
        "GRANT USAGE ON SCHEMA public TO quoted_grantee",
        "GRANT USAGE ON SCHEMA app TO quoted_grantee",
        "GRANT USAGE ON SCHEMA \"App\" TO quoted_grantee",
        "GRANT USAGE ON SCHEMA a TO quoted_grantee",
    ] {
        admin.rows(sql).await;
    }
    for table in TABLES {
        admin
            .rows(&format!("CREATE TABLE {table} (id INT PRIMARY KEY)"))
            .await;
    }
    let grantee = fixture.connect_as(ROLE, test_root_password()).await;
    (admin, grantee)
}

/// The tables the role can read, in the order of `TABLES`.
async fn readable(grantee: &mut WireSession) -> Vec<&'static str> {
    let mut readable = Vec::new();
    for table in TABLES {
        let frames = grantee.frames(&format!("SELECT id FROM {table}")).await;
        match wire::error_code(&frames).as_deref() {
            None => readable.push(table),
            Some(code) => assert_eq!(code, "42501", "{table}"),
        }
    }
    readable
}

#[test]
fn should_grant_on_exactly_the_named_table() {
    // Arrange
    let expected: Vec<_> = TABLES
        .iter()
        .map(|table| (*table, vec![*table], Vec::<&str>::new()))
        .collect();

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let (mut admin, mut grantee) = prepare(&fixture).await;
        let mut outcomes = Vec::new();
        for table in TABLES {
            admin
                .rows(&format!("GRANT SELECT ON TABLE {table} TO {ROLE}"))
                .await;
            let after_grant = readable(&mut grantee).await;
            admin
                .rows(&format!("REVOKE SELECT ON TABLE {table} FROM {ROLE}"))
                .await;
            outcomes.push((table, after_grant, readable(&mut grantee).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_revoke_on_the_quoted_table_beside_a_lower_case_one() {
    // Arrange
    let privileges = "SELECT has_table_privilege('quoted_grantee', 'orders', 'SELECT'), \
                      has_table_privilege('quoted_grantee', '\"Orders\"', 'SELECT')";
    let row = |lower: &str, quoted: &str| -> Rows {
        vec![vec![Some(lower.to_owned()), Some(quoted.to_owned())]]
    };

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let (mut admin, _grantee) = prepare(&fixture).await;
        admin
            .rows("GRANT SELECT ON TABLE \"Orders\" TO quoted_grantee")
            .await;
        let quoted = admin.rows(privileges).await;
        admin
            .rows("GRANT SELECT ON TABLE orders TO quoted_grantee")
            .await;
        admin
            .rows("REVOKE SELECT ON TABLE \"Orders\" FROM quoted_grantee")
            .await;
        (quoted, admin.rows(privileges).await)
    });

    // Assert
    assert_eq!(outcomes, (row("f", "t"), row("t", "f")));
}

#[test]
fn should_grant_on_a_quoted_table_without_a_lower_case_one() {
    // Arrange
    let grant = "GRANT SELECT ON TABLE \"Alone\" TO quoted_grantee";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let (mut admin, mut grantee) = prepare(&fixture).await;
        admin.rows("CREATE TABLE \"Alone\" (id INT)").await;
        let grant_code = wire::error_code(&admin.frames(grant).await);
        let read = wire::error_code(&grantee.frames("SELECT id FROM \"Alone\"").await);
        (grant_code, read)
    });

    // Assert
    assert_eq!(outcome, (None, None));
}

#[test]
fn should_refuse_an_unquoted_grant_target_with_a_space() {
    // Arrange
    let grant = "GRANT SELECT ON TABLE orders extra TO quoted_grantee";

    // Act
    let parsed = cassie::sql::parse_statement(grant);

    // Assert
    assert!(parsed.is_err());
}

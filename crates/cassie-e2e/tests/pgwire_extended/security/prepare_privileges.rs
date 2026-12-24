//! A role may prepare a statement without its privileges, as in PostgreSQL. The
//! privileges are checked when the statement runs.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, WireFixture, WireSession};

const ROLE: &str = "preparer";

/// The role may read `visible` and nothing else.
const SETUP: [&str; 5] = [
    "CREATE TABLE visible (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE secret (id INT PRIMARY KEY, v INT)",
    "INSERT INTO visible VALUES (1, 10)",
    "GRANT USAGE ON SCHEMA public TO preparer",
    "GRANT SELECT ON TABLE visible TO preparer",
];

/// Statements that need a privilege which the role does not hold, with the
/// arguments of their `EXECUTE`.
const REFUSED: [(&str, &str); 8] = [
    ("SELECT * FROM secret", ""),
    (
        "SELECT v FROM visible WHERE id IN (SELECT id FROM secret)",
        "",
    ),
    ("WITH s AS (SELECT * FROM secret) SELECT * FROM s", ""),
    ("SELECT v FROM visible UNION SELECT v FROM secret", ""),
    ("INSERT INTO secret VALUES ($1, $2)", "(1, 2)"),
    ("UPDATE secret SET v = 1 RETURNING v", ""),
    ("DELETE FROM visible RETURNING *", ""),
    (
        "MERGE INTO secret USING visible ON secret.id = visible.id WHEN MATCHED THEN DELETE",
        "",
    ),
];

async fn prepare(fixture: &WireFixture) -> (WireSession, WireSession) {
    let mut admin = fixture.connect().await;
    admin.create_login_role(ROLE).await;
    for sql in SETUP {
        admin.rows(sql).await;
    }
    let role = fixture.connect_as(ROLE, test_root_password()).await;
    (admin, role)
}

#[test]
fn should_refuse_to_execute_a_prepared_statement_without_its_privileges() {
    // Arrange
    let expected = REFUSED.map(|(sql, _)| (sql, None, Some("42501".to_owned())));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let (_admin, mut role) = prepare(&fixture).await;
        let mut outcomes = Vec::new();
        for (index, (sql, arguments)) in REFUSED.into_iter().enumerate() {
            let prepared = role.frames(&format!("PREPARE p{index} AS {sql}")).await;
            let executed = role.frames(&format!("EXECUTE p{index}{arguments}")).await;
            outcomes.push((
                sql,
                wire::error_code(&prepared),
                wire::error_code(&executed),
            ));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_prepare_a_statement_on_a_granted_table() {
    // Arrange
    let statement = "PREPARE readable AS SELECT v FROM visible WHERE id = $1";

    // Act
    let rows = with_wire_fixture(|fixture| async move {
        let (_admin, mut role) = prepare(&fixture).await;
        role.rows(statement).await;
        role.rows("EXECUTE readable(1)").await
    });

    // Assert
    assert_eq!(rows, vec![vec![Some("10".to_owned())]]);
}

#[test]
fn should_refuse_to_declare_a_cursor_on_an_ungranted_table() {
    // Arrange
    let declare = "DECLARE c CURSOR FOR SELECT * FROM secret";

    // Act
    let code = with_wire_fixture(|fixture| async move {
        let (_admin, mut role) = prepare(&fixture).await;
        role.rows("BEGIN").await;
        wire::error_code(&role.frames(declare).await)
    });

    // Assert
    assert_eq!(code.as_deref(), Some("42501"));
}

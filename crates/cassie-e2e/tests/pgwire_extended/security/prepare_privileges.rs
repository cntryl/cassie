//! SQL `PREPARE` checks the privileges that `Parse` checks, so a role learns
//! nothing about a table it may not use (#2059).

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture, WireSession};
use tokio::net::TcpStream;

const ROLE: &str = "preparer";

/// The role may read `visible` and nothing else.
const SETUP: [&str; 5] = [
    "CREATE TABLE visible (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE secret (id INT PRIMARY KEY, v INT)",
    "INSERT INTO visible VALUES (1, 10)",
    "GRANT USAGE ON SCHEMA public TO preparer",
    "GRANT SELECT ON TABLE visible TO preparer",
];

/// Statements that need a privilege which the role does not hold.
const REFUSED: [&str; 8] = [
    "SELECT * FROM secret",
    "SELECT v FROM visible WHERE id IN (SELECT id FROM secret)",
    "WITH s AS (SELECT * FROM secret) SELECT * FROM s",
    "SELECT v FROM visible UNION SELECT v FROM secret",
    "INSERT INTO secret VALUES ($1, $2)",
    "UPDATE secret SET v = 1 RETURNING v",
    "DELETE FROM visible RETURNING *",
    "MERGE INTO secret USING visible ON secret.id = visible.id WHEN MATCHED THEN DELETE",
];

async fn prepare(fixture: &WireFixture) -> (WireSession, WireSession) {
    let mut admin = fixture.connect().await;
    let role = format!(
        "CREATE ROLE {ROLE} LOGIN PASSWORD '{}'",
        test_root_password()
    );
    admin.rows(&role).await;
    for sql in SETUP {
        admin.rows(sql).await;
    }
    let role = fixture.connect_as(ROLE, test_root_password()).await;
    (admin, role)
}

#[test]
fn should_refuse_to_prepare_a_statement_without_its_privileges() {
    // Arrange
    let expected: Vec<_> = REFUSED
        .iter()
        .map(|sql| (*sql, Some("42501".to_owned())))
        .collect();

    // Act
    let (outcomes, kept) = with_wire_fixture(|fixture| async move {
        let (_admin, mut role) = prepare(&fixture).await;
        let mut outcomes = Vec::new();
        for (index, sql) in REFUSED.into_iter().enumerate() {
            let frames = role.frames(&format!("PREPARE p{index} AS {sql}")).await;
            outcomes.push((sql, wire::error_code(&frames)));
        }
        let kept = role.rows("SELECT name FROM pg_prepared_statements").await;
        (outcomes, kept)
    });

    // Assert
    assert_eq!(outcomes, expected);
    assert_eq!(kept, Rows::new());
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

#[test]
fn should_not_describe_an_execute_after_the_privilege_is_revoked() {
    // Arrange
    let prepared = "PREPARE readable AS SELECT * FROM visible";

    // Act
    let (code, described) = with_wire_fixture(|fixture| async move {
        let (mut admin, _role) = prepare(&fixture).await;
        let server = wire::spawn_server(fixture.cassie.clone()).await;
        let socket = TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup_as(
            &mut reader,
            &mut writer,
            ROLE,
            "postgres",
            test_root_password(),
        )
        .await;
        wire::write_frames(&mut writer, vec![wire::simple_query_frame(prepared)]).await;
        wire::read_frames_until_ready(&mut reader).await;
        admin
            .rows("REVOKE SELECT ON TABLE visible FROM preparer")
            .await;
        wire::write_frames(
            &mut writer,
            vec![
                wire::parse_frame("", "EXECUTE readable"),
                wire::describe_statement_frame(""),
                wire::sync_frame(),
            ],
        )
        .await;
        let frames = wire::read_frames_until_ready(&mut reader).await;
        server.stop().await;
        (
            wire::error_code(&frames),
            frames.iter().any(|(tag, _)| *tag == b'T'),
        )
    });

    // Assert
    assert_eq!((code.as_deref(), described), (Some("42501"), false));
}

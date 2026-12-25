//! An error in the body of a procedure is reported as the statement's own, with
//! its SQLSTATE, message and fields, in the simple and the extended protocol
//! (#2337). PostgreSQL 18.6 reports the codes below for the same bodies.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Frames, WireSession};

const SETUP: &[&str] = &[
    "CREATE TABLE ce_rows (id INT PRIMARY KEY, n INT CHECK (n > 0))",
    "CREATE TABLE ce_refs (p INT REFERENCES ce_rows (id))",
    "CREATE TABLE ce_gone (id INT)",
    "INSERT INTO ce_rows (id, n) VALUES (1, 1)",
    r#"CREATE PROCEDURE ce_unique() AS "INSERT INTO ce_rows (id, n) VALUES (1, 1)""#,
    r#"CREATE PROCEDURE ce_not_null() AS "INSERT INTO ce_rows (id, n) VALUES (NULL, 1)""#,
    r#"CREATE PROCEDURE ce_check() AS "INSERT INTO ce_rows (id, n) VALUES (2, -1)""#,
    r#"CREATE PROCEDURE ce_foreign() AS "INSERT INTO ce_refs (p) VALUES (9)""#,
    r#"CREATE PROCEDURE ce_zero() AS "SELECT 1 / 0""#,
    r#"CREATE PROCEDURE ce_cast(v TEXT) AS "SELECT CAST($1 AS INT)""#,
    r#"CREATE PROCEDURE ce_table() AS "INSERT INTO ce_gone (id) VALUES (1)""#,
    r#"CREATE PROCEDURE ce_column() AS "SELECT nocol FROM ce_rows""#,
    r#"CREATE PROCEDURE ce_function() AS "SELECT ce_nothing(id) FROM ce_rows""#,
    r#"CREATE PROCEDURE ce_missing() AS "CALL ce_nothing()""#,
    r#"CREATE PROCEDURE ce_nested() AS "CALL ce_unique()""#,
    "DROP TABLE ce_gone",
];

const FAILURES: &[(&str, &str)] = &[
    ("CALL ce_unique()", "23505"),
    ("CALL ce_not_null()", "23502"),
    ("CALL ce_check()", "23514"),
    ("CALL ce_foreign()", "23503"),
    ("CALL ce_zero()", "22012"),
    ("CALL ce_cast('x')", "22P02"),
    ("CALL ce_table()", "42P01"),
    ("CALL ce_column()", "42703"),
    ("CALL ce_function()", "42883"),
    ("CALL ce_missing()", "42883"),
    ("CALL ce_nested()", "23505"),
    // No body runs: there is no procedure of that name with that many arguments.
    ("CALL ce_nothing()", "42883"),
    ("CALL ce_unique(1)", "42883"),
];

async fn set_up(session: &mut WireSession) {
    for sql in SETUP {
        let frames = session.frames(sql).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
    }
}

async fn extended(session: &mut WireSession, sql: &str) -> Frames {
    session
        .exchange(vec![
            wire::parse_frame("", sql),
            wire::bind_frame("", "", &[]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ])
        .await
}

fn expected() -> Vec<(&'static str, Option<String>)> {
    FAILURES
        .iter()
        .map(|(sql, code)| (*sql, Some((*code).to_owned())))
        .collect()
}

/// The value of the error field `kind`, if the answer has one.
fn field(frames: &Frames, kind: char) -> Option<String> {
    let (_, payload) = frames.iter().find(|(tag, _)| *tag == b'E')?;
    wire::parse_error_fields(payload)
        .into_iter()
        .find(|(key, _)| *key == kind)
        .map(|(_, value)| value)
}

#[test]
fn should_keep_the_code_of_a_failed_body_in_the_simple_protocol() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        set_up(&mut session).await;

        // Act
        let mut answered = Vec::new();
        for (sql, _) in FAILURES {
            answered.push((*sql, wire::error_code(&session.frames(sql).await)));
        }

        // Assert
        assert_eq!(answered, expected());
    });
}

#[test]
fn should_keep_the_code_of_a_failed_body_in_the_extended_protocol() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        set_up(&mut session).await;

        // Act
        let mut answered = Vec::new();
        for (sql, _) in FAILURES {
            let frames = extended(&mut session, sql).await;
            answered.push((*sql, wire::error_code(&frames)));
        }

        // Assert
        assert_eq!(answered, expected());
    });
}

#[test]
fn should_report_the_message_of_the_statement_that_failed() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        set_up(&mut session).await;
        let direct = session
            .frames("INSERT INTO ce_rows (id, n) VALUES (1, 1)")
            .await;

        // Act
        let called = session.frames("CALL ce_unique()").await;

        // Assert
        for kind in ['M', 't', 'c', 'n'] {
            assert_eq!(field(&called, kind), field(&direct, kind), "field {kind}");
        }
        assert!(field(&called, 'n').is_some(), "{called:?}");
    });
}

// Control: the body stored nothing and the session goes on.
#[test]
fn should_answer_the_next_statement_after_a_failed_call() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        set_up(&mut session).await;
        session.frames("CALL ce_check()").await;

        // Act
        let rows = session.rows("SELECT count(*) FROM ce_rows").await;

        // Assert
        assert_eq!(rows, vec![vec![Some("1".to_owned())]]);
    });
}

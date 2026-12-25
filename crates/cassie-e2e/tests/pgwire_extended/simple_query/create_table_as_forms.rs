//! `CREATE TABLE AS` over a `VALUES` list with `ORDER BY`, `LIMIT` or
//! `OFFSET`, with a bound value and with `TEMP` (#2230). The rows are those of
//! PostgreSQL 18.6; temporary tables are refused by name.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{text_rows, with_wire_fixture, Frames, WireSession};

/// Parses, describes, binds `values` and runs `sql` in the extended protocol.
async fn bound(session: &mut WireSession, sql: &str, values: &[&str]) -> Frames {
    let described = session
        .exchange(vec![
            wire::parse_frame("", sql),
            wire::describe_statement_frame(""),
            wire::sync_frame(),
        ])
        .await;
    assert_eq!(wire::error_code(&described), None, "{sql}");
    session
        .exchange(vec![
            wire::bind_frame("", "", values),
            wire::execute_frame(""),
            wire::sync_frame(),
        ])
        .await
}

/// The SQLSTATE and message of the error in `frames`.
fn refusal(frames: &Frames) -> Option<(String, String)> {
    let (_, payload) = frames.iter().find(|(tag, _)| *tag == b'E')?;
    let fields = wire::parse_error_fields(payload);
    let field = |kind| {
        fields
            .iter()
            .find(|(key, _)| *key == kind)
            .map(|(_, value)| value.clone())
    };
    field('C').zip(field('M'))
}

#[test]
fn should_fill_a_table_from_ordered_values() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;

        // Act
        session
            .rows("CREATE TABLE o1 AS VALUES (2, 'b'), (1, 'a') ORDER BY 1")
            .await;
        let rows = session
            .rows("SELECT column1, column2 FROM o1 ORDER BY column1")
            .await;

        // Assert
        assert_eq!(rows, text_rows("1:a 2:b"));
    });
}

#[test]
fn should_keep_the_rows_that_a_limit_of_values_leaves() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;

        // Act
        session
            .rows("CREATE TABLE l1 AS VALUES (2, 'b'), (1, 'a') ORDER BY 1 LIMIT 1")
            .await;
        session
            .rows("CREATE TABLE l2 AS VALUES (2, 'b'), (1, 'a') OFFSET 1")
            .await;
        session
            .rows(
                "CREATE TABLE l3 (x, y) AS VALUES (2, 'b'), (1, 'a') ORDER BY column1 DESC LIMIT 1",
            )
            .await;
        let limited = session.rows("SELECT column1, column2 FROM l1").await;
        let skipped = session.rows("SELECT column1, column2 FROM l2").await;
        let named = session.rows("SELECT x, y FROM l3").await;

        // Assert
        assert_eq!(limited, text_rows("1:a"));
        assert_eq!(skipped, text_rows("1:a"));
        assert_eq!(named, text_rows("2:b"));
    });
}

#[test]
fn should_fill_a_table_from_ordered_values_with_a_bound_value() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;

        // Act
        let frames = bound(
            &mut session,
            "CREATE TABLE p1 AS VALUES ($1::int), (1) ORDER BY 1",
            &["7"],
        )
        .await;
        assert_eq!(refusal(&frames), None);
        let rows = session
            .rows("SELECT column1 FROM p1 ORDER BY column1")
            .await;

        // Assert
        assert_eq!(rows, text_rows("1 7"));
    });
}

// Control: an earlier change already counts the parameters of the query.
#[test]
fn should_fill_a_table_from_a_query_with_a_bound_value() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;

        // Act
        let frames = bound(
            &mut session,
            "CREATE TABLE q1 AS SELECT $1::int AS n",
            &["7"],
        )
        .await;
        assert_eq!(refusal(&frames), None);
        let rows = session.rows("SELECT n FROM q1").await;

        // Assert
        assert_eq!(rows, text_rows("7"));
    });
}

#[test]
fn should_refuse_a_temporary_table_by_name() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        let statements = [
            "CREATE TEMP TABLE t1 AS SELECT 1 AS n",
            "CREATE TEMPORARY TABLE t2 (n INT)",
            "CREATE LOCAL TEMP TABLE t3 (n INT)",
            "create global temporary table if not exists t4 (n INT)",
        ];

        // Act
        let mut refusals = Vec::new();
        for sql in statements {
            refusals.push(refusal(&session.frames(sql).await));
        }

        // Assert
        for (sql, answer) in statements.iter().zip(refusals) {
            let (code, message) = answer.unwrap_or_else(|| panic!("{sql} was accepted"));
            assert_eq!(code, "0A000", "{sql}");
            assert!(message.contains("temporary table"), "{sql}: {message}");
        }
    });
}

//! A sequence reads as a relation with `last_value`, `log_cnt` and `is_called`,
//! needs administrative rights and takes no write (#2288). The values and
//! SQLSTATEs are those of PostgreSQL 18.6, apart from `log_cnt` after a call of
//! `nextval`: Cassie reserves no values ahead.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{text_rows, with_wire_fixture, WireSession};

async fn codes(session: &mut WireSession, statements: &[&str]) -> Vec<Option<String>> {
    let mut codes = Vec::new();
    for sql in statements {
        codes.push(wire::error_code(&session.frames(sql).await));
    }
    codes
}

#[test]
fn should_read_the_state_of_a_sequence() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        session.rows("CREATE SEQUENCE sq START 5").await;

        // Act
        let new = session
            .rows("SELECT last_value, log_cnt, is_called FROM sq")
            .await;
        session.rows("SELECT nextval('sq')").await;
        let called = session.rows("SELECT last_value, is_called FROM sq").await;
        session.rows("SELECT nextval('sq')").await;
        let again = session.rows("SELECT last_value, is_called FROM sq").await;

        // Assert
        assert_eq!(new, text_rows("5:0:f"));
        assert_eq!(called, text_rows("5:t"));
        assert_eq!(again, text_rows("6:t"));
    });
}

#[test]
fn should_find_a_sequence_like_any_relation() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        session.rows("CREATE SEQUENCE sq START 3").await;
        session.rows("CREATE SCHEMA other").await;
        session.rows("CREATE SEQUENCE other.inner_sq START 8").await;

        // Act
        let aliased = session
            .rows("SELECT s.last_value + 1, s.is_called FROM public.sq AS s")
            .await;
        let starred = session.rows("SELECT * FROM sq").await;
        let own_name = session.rows("SELECT sq.last_value FROM sq").await;
        let joined = session
            .rows("SELECT a.last_value, b.last_value FROM sq a, other.inner_sq b")
            .await;
        let copied = session
            .rows("SELECT count(*) FROM (SELECT last_value FROM sq) c")
            .await;
        session.rows("SET search_path = other, public").await;
        let searched = session.rows("SELECT last_value FROM inner_sq").await;

        // Assert
        assert_eq!(aliased, text_rows("4:f"));
        assert_eq!(starred, text_rows("3:0:f"));
        assert_eq!(own_name, text_rows("3"));
        assert_eq!(joined, text_rows("3:8"));
        assert_eq!(copied, text_rows("1"));
        assert_eq!(searched, text_rows("8"));
    });
}

#[test]
fn should_read_a_sequence_in_a_subquery() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        session.rows("CREATE SEQUENCE sq START 4").await;

        // Act
        let scalar = session.rows("SELECT (SELECT last_value FROM sq) + 1").await;
        let exists = session
            .rows("SELECT 1 WHERE EXISTS (SELECT 1 FROM sq WHERE NOT is_called)")
            .await;
        let named = session
            .rows("WITH s AS (SELECT last_value FROM sq) SELECT last_value FROM s")
            .await;

        // Assert
        assert_eq!(scalar, text_rows("5"));
        assert_eq!(exists, text_rows("1"));
        assert_eq!(named, text_rows("4"));
    });
}

#[test]
fn should_describe_the_columns_of_a_sequence() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        session.rows("CREATE SEQUENCE sq").await;

        // Act
        let frames = session
            .exchange(vec![
                wire::parse_frame("", "SELECT * FROM sq"),
                wire::describe_statement_frame(""),
                wire::sync_frame(),
            ])
            .await;
        let described = frames
            .iter()
            .find(|(tag, _)| *tag == b'T')
            .map(|(_, payload)| {
                wire::parse_row_description(payload)
                    .into_iter()
                    .map(|column| (column.name, column.type_oid))
                    .collect::<Vec<_>>()
            });

        // Assert
        assert_eq!(
            described,
            Some(vec![
                ("last_value".to_owned(), 20),
                ("log_cnt".to_owned(), 20),
                ("is_called".to_owned(), 16),
            ])
        );
    });
}

#[test]
fn should_refuse_a_write_to_a_sequence() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        session.rows("CREATE SEQUENCE sq").await;
        let writes = [
            "INSERT INTO sq VALUES (1, 1, true)",
            "UPDATE sq SET last_value = 10",
            "DELETE FROM sq",
            "TRUNCATE sq",
        ];

        // Act
        let refused = codes(&mut session, &writes).await;
        let kept = session.rows("SELECT last_value, is_called FROM sq").await;

        // Assert
        assert_eq!(refused, vec![Some("42809".to_owned()); writes.len()]);
        assert_eq!(kept, text_rows("1:f"));
    });
}

#[test]
fn should_refuse_to_read_a_sequence_without_administrative_rights() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut admin = fixture.connect().await;
        admin.create_login_role("sequence_reader").await;
        admin.rows("CREATE SEQUENCE sq").await;
        let mut role = fixture
            .connect_as("sequence_reader", test_root_password())
            .await;

        // Act
        let refused = codes(
            &mut role,
            &[
                "SELECT last_value FROM sq",
                "SELECT last_value FROM pg_catalog.cassie_sequence_state",
            ],
        )
        .await;
        let listed = role
            .frames("SELECT last_value FROM pg_catalog.cassie_sequence_state")
            .await;

        // Assert
        assert_eq!(refused, vec![Some("42501".to_owned()), None]);
        assert_eq!(wire::data_rows(&listed), Vec::<Vec<Option<String>>>::new());
    });
}

//! Ordinary pgwire reads share the execution-result cache without sharing session state.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, WireFixture, WireSession};

const TOTALS: &str = "SELECT kind, SUM(amount) FROM cached_wire GROUP BY kind ORDER BY kind";

fn text_rows(rows: &[&[&str]]) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|row| row.iter().map(|value| Some((*value).to_owned())).collect())
        .collect()
}

async fn seeded(fixture: &WireFixture) -> WireSession {
    let mut session = fixture.connect().await;
    session
        .rows("CREATE TABLE cached_wire (id INTEGER PRIMARY KEY, kind TEXT, amount INTEGER)")
        .await;
    session
        .rows("INSERT INTO cached_wire VALUES (1, 'a', 10), (2, 'b', 20), (3, 'a', 5)")
        .await;
    session
}

#[test]
fn should_replay_a_repeated_simple_read_for_another_connection() {
    // Arrange
    let expected = text_rows(&[&["a", "15"], &["b", "20"]]);

    // Act
    let (first, second, hits) = with_wire_fixture(|fixture| async move {
        let mut writer = seeded(&fixture).await;
        let mut reader = fixture.connect().await;
        let first = writer.rows(TOTALS).await;
        let before = fixture.result_cache("hits");
        let second = reader.rows(TOTALS).await;
        (first, second, fixture.result_cache("hits") - before)
    });

    // Assert
    assert_eq!(first, expected);
    assert_eq!(second, expected);
    assert_eq!(hits, 1);
}

#[test]
fn should_replay_a_repeated_extended_read_only_for_equal_parameters() {
    // Arrange
    let sql = "SELECT id FROM cached_wire WHERE kind = $1 ORDER BY id";

    // Act
    let (first, repeated, other, hits) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        let first = session.extended_rows(sql, &["a"]).await;
        let before = fixture.result_cache("hits");
        let repeated = session.extended_rows(sql, &["a"]).await;
        let other = session.extended_rows(sql, &["b"]).await;
        (
            first,
            repeated,
            other,
            fixture.result_cache("hits") - before,
        )
    });

    // Assert
    assert_eq!(first, text_rows(&[&["1"], &["3"]]));
    assert_eq!(repeated, first);
    assert_eq!(other, text_rows(&[&["2"]]));
    assert_eq!(hits, 1);
}

#[test]
fn should_read_another_connections_commit_after_a_cached_read() {
    // Arrange
    let updated = text_rows(&[&["a", "15"], &["b", "21"]]);

    // Act
    let (cached, fresh) = with_wire_fixture(|fixture| async move {
        let mut writer = seeded(&fixture).await;
        let mut reader = fixture.connect().await;
        reader.rows(TOTALS).await;
        let cached = reader.rows(TOTALS).await;
        writer
            .rows("UPDATE cached_wire SET amount = 21 WHERE id = 2")
            .await;
        (cached, reader.rows(TOTALS).await)
    });

    // Assert
    assert_eq!(cached, text_rows(&[&["a", "15"], &["b", "20"]]));
    assert_eq!(fresh, updated);
}

#[test]
fn should_bypass_the_cache_after_a_write_in_the_same_message() {
    // Arrange
    let message = format!("INSERT INTO cached_wire VALUES (4, 'c', 1); {TOTALS}; SELECT 1 / 0");

    // Act
    let (staged, other, bypasses) = with_wire_fixture(|fixture| async move {
        let mut writer = seeded(&fixture).await;
        let mut reader = fixture.connect().await;
        writer.rows(TOTALS).await;
        let before = fixture.bypasses("active_transaction");
        let staged = wire::data_rows(&writer.frames(&message).await);
        let bypasses = fixture.bypasses("active_transaction") - before;
        (staged, reader.rows(TOTALS).await, bypasses)
    });

    // Assert
    assert_eq!(
        staged,
        text_rows(&[&["a", "15"], &["b", "20"], &["c", "1"]])
    );
    assert_eq!(other, text_rows(&[&["a", "15"], &["b", "20"]]));
    assert!(bypasses >= 1);
}

#[test]
fn should_bypass_the_cache_inside_an_explicit_transaction() {
    // Arrange
    let expected = text_rows(&[&["a", "15"], &["b", "20"]]);

    // Act
    let (rows, hits, bypasses) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        session.rows(TOTALS).await;
        session.rows("BEGIN ISOLATION LEVEL REPEATABLE READ").await;
        let before = (
            fixture.result_cache("hits"),
            fixture.bypasses("active_transaction"),
        );
        let rows = session.rows(TOTALS).await;
        let after = (
            fixture.result_cache("hits"),
            fixture.bypasses("active_transaction"),
        );
        session.rows("COMMIT").await;
        (rows, after.0 - before.0, after.1 - before.1)
    });

    // Assert
    assert_eq!(rows, expected);
    assert_eq!(hits, 0);
    assert_eq!(bypasses, 1);
}

#[test]
fn should_report_each_connections_own_backend_pid() {
    // Arrange
    let sql = "SELECT pg_backend_pid()";

    // Act
    let (first, second, again) = with_wire_fixture(|fixture| async move {
        let mut left = fixture.connect().await;
        let mut right = fixture.connect().await;
        let first = left.rows(sql).await;
        let second = right.rows(sql).await;
        (first, second, left.rows(sql).await)
    });

    // Assert
    assert_ne!(first, second);
    assert_eq!(first, again);
}

#[test]
fn should_read_transaction_settings_from_the_current_transaction() {
    // Arrange
    let sql = "SELECT current_setting('transaction_read_only')";

    // Act
    let (writable, restricted, bypasses) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let writable = session.rows(sql).await;
        session.rows("SET default_transaction_read_only = on").await;
        let restricted = session.rows(sql).await;
        let bypasses = fixture.bypasses("connection_dependent_function");
        (writable, restricted, bypasses)
    });

    // Assert
    assert_eq!(writable, text_rows(&[&["off"]]));
    assert_eq!(restricted, text_rows(&[&["on"]]));
    assert_eq!(bypasses, 2);
}

#[test]
fn should_resolve_a_message_local_search_path_separately() {
    // Arrange
    let sql = "SELECT marker FROM scoped_cache";
    let local = format!("SET LOCAL search_path = other_scope; {sql}");

    // Act
    let (public, scoped, public_again) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for statement in [
            "CREATE SCHEMA other_scope",
            "CREATE TABLE public.scoped_cache (marker TEXT)",
            "CREATE TABLE other_scope.scoped_cache (marker TEXT)",
            "INSERT INTO public.scoped_cache VALUES ('public')",
            "INSERT INTO other_scope.scoped_cache VALUES ('other')",
        ] {
            session.rows(statement).await;
        }
        let public = session.rows(sql).await;
        let scoped = session.rows(&local).await;
        (public, scoped, session.rows(sql).await)
    });

    // Assert
    assert_eq!(public, text_rows(&[&["public"]]));
    assert_eq!(scoped, text_rows(&[&["other"]]));
    assert_eq!(public_again, public);
}

#[test]
fn should_draw_a_new_random_result_for_each_read() {
    // Arrange
    let array = (1..=40).map(|value| value.to_string()).collect::<Vec<_>>();
    let array = format!("ARRAY[{}]", array.join(", "));
    let reads = [
        format!("SELECT array_shuffle({array})"),
        format!("SELECT array_sample({array}, 20)"),
        "SELECT id FROM sampled_cache TABLESAMPLE BERNOULLI (50) ORDER BY id".to_owned(),
    ];
    let values = (1..=128)
        .map(|id| format!("({id})"))
        .collect::<Vec<_>>()
        .join(", ");

    // Act
    let draws = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE sampled_cache (id INTEGER)")
            .await;
        session
            .rows(&format!("INSERT INTO sampled_cache VALUES {values}"))
            .await;
        let mut draws = Vec::new();
        for sql in &reads {
            draws.push((session.rows(sql).await, session.rows(sql).await));
        }
        draws
    });

    // Assert
    for (first, second) in draws {
        assert_ne!(first, second);
    }
}

#[test]
fn should_evaluate_a_bound_clock_input_for_each_read() {
    // Arrange
    let sql = "SELECT ($1::text)::timestamptz";

    // Act
    let (first, second) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let first = session.extended_rows(sql, &["now"]).await;
        (first, session.extended_rows(sql, &["now"]).await)
    });

    // Assert
    assert_ne!(first, second);
}

#[test]
fn should_reject_a_cached_read_after_its_privilege_is_revoked() {
    // Arrange
    let grants = [
        "CREATE ROLE cache_reader LOGIN PASSWORD 'reader-secret'",
        "GRANT CONNECT ON DATABASE postgres TO cache_reader",
        "GRANT USAGE ON SCHEMA public TO cache_reader",
        "GRANT SELECT ON TABLE public.cached_wire TO cache_reader",
    ];

    // Act
    let (allowed, denied) = with_wire_fixture(|fixture| async move {
        let mut owner = seeded(&fixture).await;
        for grant in grants {
            owner.rows(grant).await;
        }
        let mut reader = fixture.connect_as("cache_reader", "reader-secret").await;
        reader.rows(TOTALS).await;
        let allowed = reader.rows(TOTALS).await;
        owner
            .rows("REVOKE SELECT ON TABLE public.cached_wire FROM cache_reader")
            .await;
        (allowed, wire::error_code(&reader.frames(TOTALS).await))
    });

    // Assert
    assert_eq!(allowed, text_rows(&[&["a", "15"], &["b", "20"]]));
    assert_eq!(denied.as_deref(), Some("42501"));
}

#[test]
fn should_keep_embedded_column_metadata_after_a_cached_wire_read() {
    // Arrange
    let sql = "SELECT id, kind, amount, NULL AS nothing, 'x' AS label FROM cached_wire ORDER BY id";

    // Act
    let (uncached, cached) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture).await;
        let embedded = fixture
            .cassie
            .create_session("root", Some("postgres".to_owned()));
        let read = || {
            fixture
                .cassie
                .execute_sql(&embedded, sql, vec![])
                .expect("embedded read")
        };
        let uncached = read();
        // Move the data epoch so the next cached entry comes from the wire.
        session
            .rows("UPDATE cached_wire SET amount = amount WHERE id = 1")
            .await;
        session.rows(sql).await;
        (uncached, read())
    });

    // Assert
    assert_eq!(cached.columns(), uncached.columns());
    assert_eq!(cached.rows(), uncached.rows());
}

#[test]
fn should_advance_a_sequence_for_each_equal_read() {
    // Arrange
    let sql = "SELECT nextval('cached_sequence')";

    // Act
    let reads = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("CREATE SEQUENCE cached_sequence").await;
        (session.rows(sql).await, session.rows(sql).await)
    });

    // Assert
    assert_eq!(reads, (text_rows(&[&["1"]]), text_rows(&[&["2"]])));
}

#[test]
fn should_read_an_empty_table_after_a_truncate() {
    // Arrange
    let tables = [
        ("CREATE TABLE truncated (id INTEGER, body TEXT)", None),
        (
            "CREATE TABLE truncated (id INTEGER, body TEXT) USING columnar",
            None,
        ),
        (
            "CREATE TABLE truncated (id INTEGER, body TEXT)",
            Some("CREATE INDEX truncated_body ON truncated USING fulltext (body)"),
        ),
    ];
    let truncates = [
        vec!["TRUNCATE truncated"],
        vec!["BEGIN", "TRUNCATE truncated", "COMMIT"],
        vec![
            "BEGIN",
            "TRUNCATE truncated",
            "INSERT INTO kept VALUES (1)",
            "COMMIT",
        ],
        vec![
            "BEGIN",
            "TRUNCATE truncated",
            "UPDATE kept SET id = id",
            "COMMIT",
        ],
    ];

    // Act
    let mut reads = Vec::new();
    for (table, index) in tables {
        for truncate in &truncates {
            reads.push(with_wire_fixture(|fixture| async move {
                let mut writer = fixture.connect().await;
                let mut reader = fixture.connect().await;
                writer.rows("CREATE TABLE kept (id INTEGER)").await;
                writer.rows("INSERT INTO kept VALUES (0)").await;
                writer.rows(table).await;
                if let Some(index) = index {
                    writer.rows(index).await;
                }
                writer
                    .rows("INSERT INTO truncated VALUES (1, 'red fox'), (2, 'grey fox')")
                    .await;
                let filled = reader.rows("SELECT COUNT(*) FROM truncated").await;
                for statement in truncate {
                    writer.rows(statement).await;
                }
                let emptied = reader.rows("SELECT COUNT(*) FROM truncated").await;
                (table, truncate, filled, emptied)
            }));
        }
    }

    // Assert
    for (table, truncate, filled, _) in &reads {
        assert_eq!(filled, &text_rows(&[&["2"]]), "{table} {truncate:?}");
    }
    let stale = reads
        .iter()
        .filter(|(.., emptied)| emptied != &text_rows(&[&["0"]]))
        .map(|(table, truncate, ..)| (*table, *truncate))
        .collect::<Vec<_>>();
    assert_eq!(stale, Vec::new());
}

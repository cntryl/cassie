//! The names that `USING` of a type change can read, over the wire and in a
//! transaction (#2411). Values and codes are PostgreSQL 18.6's.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{text_rows as rows, with_wire_fixture};

const TABLES: [&str; 4] = [
    "CREATE TABLE t (id INT PRIMARY KEY, c INT, d INT)",
    "INSERT INTO t VALUES (1, 10, 100), (2, 20, 200)",
    "CREATE TABLE other (c INT)",
    "INSERT INTO other VALUES (77)",
];

#[test]
fn should_refuse_an_unknown_name_in_using_in_a_transaction() {
    // Arrange
    let names = [
        "nosuch",
        "t.nosuch",
        "public.t.nosuch",
        "other.c",
        "\"T\".c",
    ];

    // Act
    let (codes, held) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in TABLES {
            session.rows(sql).await;
        }
        let mut codes = Vec::new();
        for name in names {
            session.rows("BEGIN").await;
            let sql = format!("ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {name}::text");
            codes.push(wire::error_code(&session.frames(&sql).await));
            session.rows("ROLLBACK").await;
        }
        let held = "SELECT id, c, pg_typeof(c)::text FROM t ORDER BY id";
        (codes, session.rows(held).await)
    });

    // Assert
    let expected = ["42703", "42703", "42703", "42P01", "42P01"];
    assert_eq!(codes, expected.map(|code| Some(code.to_owned())));
    assert_eq!(held, rows("1:10:integer 2:20:integer"));
}

#[test]
fn should_read_a_column_by_its_full_name_in_a_transaction() {
    // Arrange
    let names = ["d", "t.d", "public.t.d", "postgres.public.t.d"];
    let tables = ["t", "public.t"];

    // Act
    let stored = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in TABLES {
            session.rows(sql).await;
        }
        let mut stored = Vec::new();
        for table in tables {
            for name in names {
                session.rows("BEGIN").await;
                session
                    .rows(&format!(
                        "ALTER TABLE {table} ALTER COLUMN c TYPE TEXT USING {name}::text"
                    ))
                    .await;
                stored.push(session.rows("SELECT id, c FROM t ORDER BY id").await);
                session.rows("ROLLBACK").await;
            }
        }
        stored
    });

    // Assert
    assert_eq!(
        stored,
        vec![rows("1:100 2:200"); tables.len() * names.len()]
    );
}

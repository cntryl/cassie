//! The catalog views of a `REPEATABLE READ` transaction answer after another
//! session drops, renames and creates tables (#2281). PostgreSQL 18.6 returns
//! the rows below: those of the transaction's own catalog.

use crate::support_wire_sessions::{text_rows, with_wire_fixture, WireFixture, WireSession};

const SETUP: [&str; 3] = [
    "CREATE TABLE cat_kept (id INT)",
    "CREATE TABLE cat_gone (id INT PRIMARY KEY, v TEXT DEFAULT 'x')",
    "CREATE TABLE cat_moved (id INT UNIQUE, w TEXT)",
];

const CHANGES: [&str; 3] = [
    "DROP TABLE cat_gone",
    "ALTER TABLE cat_moved RENAME TO cat_moved_on",
    "CREATE TABLE cat_fresh (id INT)",
];

/// A reader whose transaction took its view before the other session changed
/// the tables.
async fn reader_behind_the_changes(fixture: &WireFixture) -> WireSession {
    let mut reader = fixture.connect().await;
    let mut other = fixture.connect().await;
    for sql in SETUP {
        reader.rows(sql).await;
    }
    reader.rows("BEGIN ISOLATION LEVEL REPEATABLE READ").await;
    reader.rows("SELECT count(*) FROM cat_kept").await;
    for sql in CHANGES {
        other.rows(sql).await;
    }
    reader
}

#[test]
fn should_list_columns_after_another_session_drops_a_table() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut reader = reader_behind_the_changes(&fixture).await;

        // Act
        let attributes = reader
            .rows(
                "SELECT c.relname, a.attname, a.attnum FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 WHERE c.relname LIKE 'cat%' AND c.relkind = 'r' AND a.attnum > 0 \
                 ORDER BY 1, 3",
            )
            .await;
        let columns = reader
            .rows(
                "SELECT table_name, column_name FROM information_schema.columns \
                 WHERE table_name LIKE 'cat%' ORDER BY 1, ordinal_position",
            )
            .await;
        reader.rows("COMMIT").await;

        // Assert
        assert_eq!(
            attributes,
            text_rows("cat_gone:id:1 cat_gone:v:2 cat_kept:id:1 cat_moved:id:1 cat_moved:w:2")
        );
        assert_eq!(
            columns,
            text_rows("cat_gone:id cat_gone:v cat_kept:id cat_moved:id cat_moved:w")
        );
    });
}

#[test]
fn should_read_the_other_catalogs_after_another_session_drops_a_table() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut reader = reader_behind_the_changes(&fixture).await;

        // Act
        let tables = reader
            .rows("SELECT relname FROM pg_class WHERE relname LIKE 'cat%' AND relkind = 'r' ORDER BY 1")
            .await;
        let indexes = reader
            .rows("SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid WHERE c.relname LIKE 'cat%'")
            .await;
        let defaults = reader
            .rows("SELECT count(*) FROM pg_attrdef d JOIN pg_class c ON c.oid = d.adrelid WHERE c.relname LIKE 'cat%'")
            .await;
        let keys = reader
            .rows("SELECT count(*) FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid WHERE c.relname LIKE 'cat%' AND k.contype IN ('p', 'u')")
            .await;
        reader.rows("COMMIT").await;

        // Assert
        assert_eq!(tables, text_rows("cat_gone cat_kept cat_moved"));
        assert_eq!(indexes, text_rows("2"));
        assert_eq!(defaults, text_rows("1"));
        assert_eq!(keys, text_rows("2"));
    });
}

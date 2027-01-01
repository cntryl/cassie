//! Types that a view or a column default names find the same type for every
//! session.

use crate::support_sql_script::{on, sql, Database};

const SETUP: &[&str] = &[
    "CREATE SCHEMA s1",
    "CREATE TYPE s1.mood AS ENUM ('sad', 'ok')",
    "CREATE TYPE mood AS ENUM ('other', 'ok')",
    "CREATE DOMAIN s1.pos AS INT CHECK (VALUE > 0)",
    "CREATE TABLE numbers (n INT)",
    "INSERT INTO numbers VALUES (1)",
];

/// Refs #2788.
#[test]
fn should_find_the_types_of_a_view_through_the_path_it_was_created_with() {
    // Arrange
    let mut database = Database::with(SETUP);
    let script = [
        sql("SET search_path TO s1, public").succeeds(),
        sql("CREATE VIEW public.feelings AS SELECT n::pos AS n, 'sad'::mood AS m FROM numbers")
            .succeeds(),
        on("other", "SELECT * FROM feelings").returns(&["1|sad"]),
        on("other", "CREATE DOMAIN pos AS INT CHECK (VALUE > 5)").succeeds(),
        on("other", "SELECT * FROM feelings").returns(&["1|sad"]),
        on(
            "other",
            "CREATE VIEW twice AS SELECT f.n + 1 AS n, f.m FROM feelings f",
        )
        .succeeds(),
        on("other", "SELECT * FROM twice").returns(&["2|sad"]),
        sql("ALTER SCHEMA s1 RENAME TO s2").succeeds(),
        on("other", "SELECT * FROM twice").returns(&["2|sad"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2787.
#[test]
fn should_take_a_default_that_names_its_type_with_the_schema() {
    // Arrange
    let mut database = Database::with(SETUP);
    let script = [
        sql("CREATE TABLE made (n INT, m s1.mood DEFAULT 'ok'::s1.mood, p s1.pos DEFAULT 4::s1.pos)")
            .succeeds(),
        sql("CREATE TABLE changed (m s1.mood)").succeeds(),
        sql("ALTER TABLE changed ALTER m SET DEFAULT 'sad'::s1.mood").succeeds(),
        sql("ALTER TABLE changed ADD COLUMN o mood DEFAULT 'other'::public.mood").succeeds(),
        sql("ALTER SCHEMA s1 RENAME TO s2").succeeds(),
        on("other", "INSERT INTO made (n) VALUES (1)").succeeds(),
        on("other", "INSERT INTO changed DEFAULT VALUES").succeeds(),
        sql("SELECT * FROM made").returns(&["1|ok|4"]),
        sql("SELECT * FROM changed").returns(&["sad|other"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2787.
#[test]
fn should_refuse_a_default_of_another_type_for_an_enum_column() {
    // Arrange
    let mut database = Database::with(SETUP);
    let script = ["'ok'::public.mood", "'other'::public.mood"].map(|default| {
        sql(&format!("CREATE TABLE made (m s1.mood DEFAULT {default})")).fails("42804")
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

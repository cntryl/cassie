//! Domains over a named enum (#2449). Every answer is that of `PostgreSQL` 19.

use crate::support_sql_script::{sql, Database, Step};

const SETUP: [&str; 5] = [
    "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
    "CREATE DOMAIN feeling AS mood",
    "CREATE DOMAIN good AS mood NOT NULL DEFAULT 'ok' CHECK (VALUE > 'sad')",
    "CREATE TABLE e (id INT PRIMARY KEY, f feeling, g good)",
    "INSERT INTO e (id, f) VALUES (1, 'ok')",
];

fn differences(script: &[Step]) -> String {
    Database::with(&SETUP).differences(script)
}

#[test]
fn should_read_as_well_as_check_the_values_of_a_domain_over_an_enum() {
    // Arrange
    let script = [
        sql("INSERT INTO e VALUES (2, 'happy', 'happy'), (3, 'sad', 'ok')").completes("INSERT 0 2"),
        sql("INSERT INTO e VALUES (4, 'sad', 'sad')").fails("23514"),
        sql("INSERT INTO e VALUES (4, 'bogus', 'ok')").fails("22P02"),
        sql("INSERT INTO e VALUES (4, 'sad', NULL)").fails("23502"),
        sql("SELECT id, f, g, f < 'happy', to_jsonb(f) FROM e ORDER BY f, id").returns(&[
            r#"3|sad|ok|t|"sad""#,
            r#"1|ok|ok|t|"ok""#,
            r#"2|happy|happy|f|"happy""#,
        ]),
        sql("SELECT max(f), min(f) FROM e").returns(&["happy|sad"]),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_let_a_domain_follow_the_labels_of_its_enum() {
    // Arrange
    let script = [
        sql("ALTER TYPE mood ADD VALUE 'great'").completes("ALTER TYPE"),
        sql("INSERT INTO e VALUES (2, 'great', 'great')").completes("INSERT 0 1"),
        sql("ALTER TYPE mood RENAME VALUE 'sad' TO 'blue'").completes("ALTER TYPE"),
        sql("INSERT INTO e VALUES (3, 'blue', 'blue')").fails("23514"),
        sql("INSERT INTO e VALUES (3, 'sad', 'ok')").fails("22P02"),
        sql("INSERT INTO e VALUES (3, 'blue', 'happy')").completes("INSERT 0 1"),
        sql("ALTER TYPE mood RENAME VALUE 'ok' TO 'fine'").completes("ALTER TYPE"),
        sql("INSERT INTO e (id) VALUES (4)").completes("INSERT 0 1"),
        sql("ALTER TYPE mood RENAME TO temper").completes("ALTER TYPE"),
        sql("SELECT id, f, g, pg_typeof(f), pg_typeof(g::temper) FROM e ORDER BY id").returns(&[
            "1|fine|fine|feeling|temper",
            "2|great|great|feeling|temper",
            "3|blue|happy|feeling|temper",
            "4|NULL|fine|feeling|temper",
        ]),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_keep_a_text_comparison_in_a_check_when_a_label_is_renamed() {
    // Arrange
    let script = [
        sql("CREATE DOMAIN plain AS mood CHECK (VALUE::text <> 'sad')").completes("CREATE DOMAIN"),
        sql("SELECT 'sad'::plain").fails("23514"),
        sql("ALTER TYPE mood RENAME VALUE 'sad' TO 'blue'").completes("ALTER TYPE"),
        sql("SELECT 'blue'::plain").returns(&["blue"]),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_refuse_an_unknown_label_in_a_domain_definition() {
    // Arrange
    let script = [
        sql("CREATE DOMAIN bad AS mood CHECK (VALUE = 'bogus')").fails("22P02"),
        sql("CREATE DOMAIN bad AS mood DEFAULT 'bogus'").fails("22P02"),
        sql("ALTER DOMAIN feeling ADD CHECK (VALUE <> 'bogus')").fails("22P02"),
        sql("SELECT 'ok'::bad").fails("42704"),
        sql("SELECT 'ok'::feeling").returns(&["ok"]),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_keep_an_enum_that_a_domain_uses() {
    // Arrange
    let script = [
        sql("DROP TYPE mood").fails("2BP01"),
        sql("SELECT f, g FROM e").returns(&["ok|ok"]),
        sql("DROP TABLE e").completes("DROP TABLE"),
        sql("DROP TYPE mood").fails("2BP01"),
        sql("DROP DOMAIN feeling, good").completes("DROP DOMAIN"),
        sql("DROP TYPE mood").completes("DROP TYPE"),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_name_the_domain_of_an_outer_as_well_as_an_excluded_column() {
    // Arrange
    let script = [
        sql("SELECT (SELECT pg_typeof(e.f)), pg_typeof(f) FROM e").returns(&["feeling|feeling"]),
        sql(
            "INSERT INTO e VALUES (1, 'sad', 'ok') ON CONFLICT (id) DO UPDATE SET f = excluded.f \
             RETURNING pg_typeof(f)",
        )
        .returns(&["feeling"]),
        sql("CREATE TABLE n (id INT PRIMARY KEY, t TEXT, f feeling)").completes("CREATE TABLE"),
        sql("INSERT INTO n VALUES (1)").completes("INSERT 0 1"),
        sql(
            "INSERT INTO n VALUES (1, '', 'ok') ON CONFLICT (id) DO UPDATE SET \
             t = pg_typeof(excluded.f)::text || (SELECT pg_typeof(excluded.f)::text) RETURNING t",
        )
        .returns(&["feelingfeeling"]),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_cast_to_the_enum_in_a_domain_check() {
    // Arrange
    let script = [
        sql("CREATE DOMAIN cast_check AS mood CHECK (VALUE > 'sad'::mood)")
            .completes("CREATE DOMAIN"),
        sql("SELECT 'ok'::cast_check").returns(&["ok"]),
        sql("SELECT 'sad'::cast_check").fails("23514"),
        sql("ALTER TYPE mood RENAME VALUE 'sad' TO 'blue'").completes("ALTER TYPE"),
        sql("ALTER TYPE mood RENAME TO \"Temper\"").completes("ALTER TYPE"),
        sql("SELECT 'ok'::cast_check").returns(&["ok"]),
        sql("SELECT 'blue'::cast_check").fails("23514"),
        sql("CREATE DOMAIN bad AS \"Temper\" CHECK (VALUE > 'sad'::\"Temper\")").fails("22P02"),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A written row shows the name of an object as a query does.
#[test]
fn should_name_the_objects_in_a_returned_row() {
    // Arrange
    let script = [
        sql("INSERT INTO e VALUES (2, 'ok', 'ok') RETURNING pg_typeof(g), 'e'::regclass, id::regtype, pg_typeof(id)::oid")
            .returns(&["good|e|2|23"]),
        sql("UPDATE e SET f = 'sad' WHERE id = 2 RETURNING pg_typeof(f), pg_typeof(old.g), pg_typeof(new.id)").returns(&["feeling|good|integer"]),
        sql("DELETE FROM e WHERE id = 2 RETURNING pg_typeof(id)").returns(&["integer"]),
    ];

    // Act
    let differences = differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

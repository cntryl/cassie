//! A sequence keeps its owning column through table, column and schema renames.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// A column that owns its sequence, as `SERIAL` or by `OWNED BY`.
const OWNERS: [(&str, &[&str]); 2] = [
    (
        "serial",
        &[
            "CREATE SCHEMA s1",
            "CREATE TABLE s1.t (a SERIAL, v INTEGER)",
        ],
    ),
    (
        "owned",
        &[
            "CREATE SCHEMA s1",
            "CREATE SEQUENCE s1.sq",
            "CREATE TABLE s1.t (a INTEGER DEFAULT nextval('s1.sq'), v INTEGER)",
            "ALTER SEQUENCE s1.sq OWNED BY s1.t.a",
        ],
    ),
];

/// Each kind of rename, with the names the owner has afterwards.
const RENAMES: [(&str, &str, &str); 3] = [
    ("ALTER TABLE s1.t RENAME TO u", "s1.u", "a"),
    ("ALTER TABLE s1.t RENAME COLUMN a TO b", "s1.t", "b"),
    ("ALTER SCHEMA s1 RENAME TO s2", "s2.t", "a"),
];

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        let _ = fixture.rows(sql);
    }
}

fn found(fixture: &SqlFixture, table: &str, column: &str) -> bool {
    let rows = fixture.rows(&format!(
        "SELECT pg_get_serial_sequence('{table}', '{column}')"
    ));
    matches!(rows[0][0], Value::String(_))
}

fn sequences(fixture: &SqlFixture) -> usize {
    fixture
        .rows("SELECT relname FROM pg_class WHERE relkind = 'S'")
        .len()
}

fn integers(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

/// An owner that has used one number of its sequence and was then renamed.
fn renamed(label: &str, setup: &[&str], rename: &str) -> SqlFixture {
    let fixture = sql_fixture(&format!("sequence-owner-{label}"), setup);
    run(&fixture, &["INSERT INTO s1.t (v) VALUES (1)", rename]);
    fixture
}

#[test]
fn should_find_the_sequence_by_the_new_owner_after_each_rename() {
    for (label, setup) in OWNERS {
        for (rename, table, column) in RENAMES {
            // Arrange
            let fixture = renamed(label, setup, rename);

            // Act
            let sequence = found(&fixture, table, column);

            // Assert
            assert!(sequence, "{label}: {rename}");
        }
    }
}

#[test]
fn should_restart_the_sequence_of_a_renamed_owner() {
    for (label, setup) in OWNERS {
        for (rename, table, column) in RENAMES {
            // Arrange
            let fixture = renamed(label, setup, rename);

            // Act
            run(
                &fixture,
                &[
                    &format!("TRUNCATE {table} RESTART IDENTITY"),
                    &format!("INSERT INTO {table} (v) VALUES (2)"),
                ],
            );

            // Assert
            assert_eq!(
                fixture.rows(&format!("SELECT {column} FROM {table}")),
                integers(&[1]),
                "{label}: {rename}"
            );
        }
    }
}

#[test]
fn should_drop_the_sequence_with_the_renamed_table() {
    for (label, setup) in OWNERS {
        for (rename, table, _) in RENAMES {
            // Arrange
            let fixture = renamed(label, setup, rename);

            // Act
            run(&fixture, &[&format!("DROP TABLE {table}")]);

            // Assert
            assert_eq!(sequences(&fixture), 0, "{label}: {rename}");
        }
    }
}

#[test]
fn should_keep_a_sequence_when_the_old_column_name_is_reused() {
    for (label, setup) in OWNERS {
        // Arrange
        let fixture = renamed(label, setup, "ALTER TABLE s1.t RENAME COLUMN a TO b");

        // Act
        run(
            &fixture,
            &[
                "ALTER TABLE s1.t ADD COLUMN a INTEGER",
                "ALTER TABLE s1.t DROP COLUMN a",
                "INSERT INTO s1.t (v) VALUES (2)",
            ],
        );

        // Assert
        assert_eq!(
            fixture.rows("SELECT b FROM s1.t ORDER BY v"),
            integers(&[1, 2]),
            "{label}"
        );
    }
}

#[test]
fn should_keep_a_sequence_when_the_old_schema_name_is_reused() {
    for (label, setup) in OWNERS {
        // Arrange
        let fixture = renamed(label, setup, "ALTER SCHEMA s1 RENAME TO s2");

        // Act
        run(
            &fixture,
            &[
                "CREATE SCHEMA s1",
                "CREATE TABLE s1.t (x INTEGER)",
                "DROP TABLE s1.t",
                "INSERT INTO s2.t (v) VALUES (2)",
            ],
        );

        // Assert
        assert_eq!(
            fixture.rows("SELECT a FROM s2.t ORDER BY v"),
            integers(&[1, 2]),
            "{label}"
        );
    }
}

#[test]
fn should_commit_a_rename_followed_by_an_insert_in_one_transaction() {
    // A renamed sequence cannot be advanced before COMMIT, so the table rename
    // of a SERIAL column and schema renames are not among these.
    let cases = [
        (0, "ALTER TABLE s1.t RENAME COLUMN a TO b", "s1.t", "b"),
        (1, "ALTER TABLE s1.t RENAME COLUMN a TO b", "s1.t", "b"),
        (1, "ALTER TABLE s1.t RENAME TO u", "s1.u", "a"),
    ];

    for (owner, rename, table, column) in cases {
        let (label, setup) = OWNERS[owner];
        // Arrange
        let fixture = sql_fixture(&format!("sequence-owner-insert-{label}"), setup);
        run(&fixture, &["INSERT INTO s1.t (v) VALUES (1)"]);

        // Act
        run(
            &fixture,
            &[
                "BEGIN",
                rename,
                &format!("INSERT INTO {table} (v) VALUES (2)"),
                "COMMIT",
            ],
        );

        // Assert
        assert_eq!(
            fixture.rows(&format!("SELECT {column} FROM {table} ORDER BY v")),
            integers(&[1, 2]),
            "{label}: {rename}"
        );
        assert!(found(&fixture, table, column), "{label}: {rename}");
    }
}

#[test]
fn should_keep_the_new_owner_given_a_restart_in_the_same_transaction() {
    for (label, setup) in OWNERS {
        // Arrange
        let fixture = sql_fixture(&format!("sequence-owner-restart-{label}"), setup);
        run(&fixture, &["INSERT INTO s1.t (v) VALUES (1)"]);

        // Act
        run(
            &fixture,
            &[
                "BEGIN",
                "ALTER TABLE s1.t RENAME COLUMN a TO b",
                "TRUNCATE s1.t RESTART IDENTITY",
                "COMMIT",
            ],
        );

        // Assert
        assert!(found(&fixture, "s1.t", "b"), "{label}");
    }
}

#[test]
fn should_keep_the_old_owner_after_a_rolled_back_rename() {
    for (label, setup) in OWNERS {
        // Arrange
        let fixture = sql_fixture(&format!("sequence-owner-rollback-{label}"), setup);
        run(
            &fixture,
            &["BEGIN", "ALTER TABLE s1.t RENAME COLUMN a TO b", "ROLLBACK"],
        );
        let kept = found(&fixture, "s1.t", "a");

        // Act
        run(&fixture, &["DROP TABLE s1.t"]);

        // Assert
        assert!(kept, "{label}");
        assert_eq!(sequences(&fixture), 0, "{label}");
    }
}

#[test]
fn should_own_a_quoted_column_by_its_exact_name() {
    let declarations = [
        ["CREATE SEQUENCE sq", "ALTER SEQUENCE sq OWNED BY t.\"Id\""],
        ["CREATE SEQUENCE sq OWNED BY t.\"Id\"", "SELECT 1"],
    ];

    for declaration in declarations {
        // Arrange
        let fixture = sql_fixture(
            "sequence-owner-quoted",
            &["CREATE TABLE t (\"Id\" INTEGER, v INTEGER)"],
        );
        run(&fixture, &declaration);
        let owned = found(&fixture, "t", "Id");

        // Act
        run(&fixture, &["ALTER TABLE t DROP COLUMN \"Id\""]);

        // Assert
        assert!(owned, "{declaration:?}");
        assert_eq!(sequences(&fixture), 0, "{declaration:?}");
    }
}

#[test]
fn should_publish_the_new_owner_when_a_schema_is_renamed_in_the_same_transaction() {
    for (label, setup) in OWNERS {
        // Arrange
        let fixture = sql_fixture(&format!("sequence-owner-reload-{label}"), setup);
        run(&fixture, &["CREATE SCHEMA s9"]);

        // Act
        run(
            &fixture,
            &[
                "BEGIN",
                "ALTER TABLE s1.t RENAME TO u",
                "ALTER SCHEMA s9 RENAME TO s8",
                "COMMIT",
            ],
        );

        // Assert
        assert!(found(&fixture, "s1.u", "a"), "{label}");
        run(&fixture, &["DROP TABLE s1.u"]);
        assert_eq!(sequences(&fixture), 0, "{label}");
    }
}

#[test]
fn should_store_the_last_owner_of_renames_that_return_to_the_first_names() {
    for (label, setup) in OWNERS {
        // Arrange
        let fixture = sql_fixture(&format!("sequence-owner-return-{label}"), setup);
        run(
            &fixture,
            &[
                "CREATE SCHEMA s9",
                "BEGIN",
                "ALTER TABLE s1.t RENAME COLUMN a TO b",
                "ALTER TABLE s1.t RENAME TO u",
                "ALTER TABLE s1.u RENAME COLUMN b TO a",
                "ALTER TABLE s1.u RENAME TO t",
                "COMMIT",
            ],
        );

        // Act
        // A schema rename reads the sequences again from storage.
        run(&fixture, &["ALTER SCHEMA s9 RENAME TO s8"]);

        // Assert
        assert!(found(&fixture, "s1.t", "a"), "{label}");
        run(&fixture, &["DROP TABLE s1.t"]);
        assert_eq!(sequences(&fixture), 0, "{label}");
    }
}

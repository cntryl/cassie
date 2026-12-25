//! A transaction that renames a `SERIAL` or identity table, or its schema, goes
//! on writing to it (#2175, #2263). Expected rows are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const KINDS: [(&str, &str); 2] = [
    ("serial", "CREATE TABLE s.t (id SERIAL, v INT)"),
    (
        "identity",
        "CREATE TABLE s.t (id INT GENERATED ALWAYS AS IDENTITY, v INT)",
    ),
];

/// Each rename, with the name the table has afterwards.
const RENAMES: [(&str, &str); 2] = [
    ("ALTER TABLE s.t RENAME TO u", "s.u"),
    ("ALTER SCHEMA s RENAME TO s2", "s2.t"),
];

/// A table that has used one number of its sequence.
fn used(label: &str, table: &str) -> SqlFixture {
    sql_fixture(
        &format!("renamed-sequence-{label}"),
        &["CREATE SCHEMA s", table, "INSERT INTO s.t (v) VALUES (0)"],
    )
}

/// Runs every statement and returns what failed.
fn failures(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .filter_map(|sql| {
            let error = fixture.execute(sql).err()?;
            Some(format!("{sql}: {error}"))
        })
        .collect()
}

fn insert(table: &str, value: i64) -> String {
    format!("INSERT INTO {table} (v) VALUES ({value})")
}

fn stored(fixture: &SqlFixture, table: &str) -> Vec<Vec<Value>> {
    fixture.rows(&format!("SELECT id, v FROM {table} ORDER BY v"))
}

fn numbered(rows: &[(i64, i64)]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|(id, value)| vec![Value::Int64(*id), Value::Int64(*value)])
        .collect()
}

#[test]
fn should_insert_into_a_table_renamed_by_the_same_transaction() {
    // Arrange
    let fixture = sql_fixture(
        "renamed-sequence-first",
        &["CREATE TABLE d (id SERIAL PRIMARY KEY, v INT)"],
    );

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE d RENAME TO e",
            "INSERT INTO e (v) VALUES (1)",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(stored(&fixture, "e"), numbered(&[(1, 1)]));
}

#[test]
fn should_take_the_next_number_after_each_rename() {
    for (kind, table) in KINDS {
        for (rename, renamed) in RENAMES {
            // Arrange
            let fixture = used(&format!("next-{kind}"), table);

            // Act
            let failed = failures(&fixture, &["BEGIN", rename, &insert(renamed, 1), "COMMIT"]);

            // Assert
            assert_eq!(failed, Vec::<String>::new(), "{kind}: {rename}");
            let _ = fixture.rows(&insert(renamed, 2));
            assert_eq!(
                stored(&fixture, renamed),
                numbered(&[(1, 0), (2, 1), (3, 2)]),
                "{kind}: {rename}"
            );
        }
    }
}

#[test]
fn should_not_return_numbers_on_a_rollback_to_savepoint() {
    for (kind, table) in KINDS {
        for (rename, renamed) in RENAMES {
            // Arrange
            let fixture = used(&format!("savepoint-{kind}"), table);

            // Act
            let failed = failures(
                &fixture,
                &[
                    "BEGIN",
                    rename,
                    "SAVEPOINT a",
                    &insert(renamed, 1),
                    "ROLLBACK TO SAVEPOINT a",
                    &insert(renamed, 2),
                    "COMMIT",
                ],
            );

            // Assert
            assert_eq!(failed, Vec::<String>::new(), "{kind}: {rename}");
            let _ = fixture.rows(&insert(renamed, 3));
            assert_eq!(
                stored(&fixture, renamed),
                numbered(&[(1, 0), (3, 2), (4, 3)]),
                "{kind}: {rename}"
            );
        }
    }
}

#[test]
fn should_insert_into_a_table_renamed_twice_by_the_same_transaction() {
    // Arrange
    let fixture = used("twice", KINDS[0].1);
    let _ = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE s.t RENAME TO u",
            "ALTER TABLE s.u RENAME TO w",
        ],
    );

    // Act
    let failed = failures(&fixture, &[&insert("s.w", 1), &insert("s.w", 2)]);
    let current = fixture
        .execute("SELECT currval(pg_get_serial_sequence('s.w', 'id'))")
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string());
    let committed = failures(&fixture, &["COMMIT"]);

    // Assert
    assert_eq!((failed, committed), (Vec::new(), Vec::new()));
    assert_eq!(current, Ok(vec![vec![Value::Int64(3)]]));
    assert_eq!(stored(&fixture, "s.w"), numbered(&[(1, 0), (2, 1), (3, 2)]));
}

#[test]
fn should_insert_after_a_rename_back_to_the_first_name() {
    let renames = [
        ["ALTER TABLE s.t RENAME TO u", "ALTER TABLE s.u RENAME TO t"],
        ["ALTER SCHEMA s RENAME TO s2", "ALTER SCHEMA s2 RENAME TO s"],
    ];

    for [away, back] in renames {
        // Arrange
        let fixture = used("back", KINDS[0].1);

        // Act
        let failed = failures(
            &fixture,
            &["BEGIN", away, back, &insert("s.t", 1), "COMMIT"],
        );

        // Assert
        assert_eq!(failed, Vec::<String>::new(), "{away}");
        let _ = fixture.rows(&insert("s.t", 2));
        assert_eq!(
            stored(&fixture, "s.t"),
            numbered(&[(1, 0), (2, 1), (3, 2)]),
            "{away}"
        );
    }
}

#[test]
fn should_write_to_both_tables_of_a_swap() {
    // Arrange
    let fixture = used("swap", KINDS[0].1);

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE s.t RENAME TO old_t",
            "CREATE TABLE s.t (id SERIAL, v INT)",
            &insert("s.t", 1),
            &insert("s.old_t", 2),
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(stored(&fixture, "s.t"), numbered(&[(1, 1)]));
    assert_eq!(stored(&fixture, "s.old_t"), numbered(&[(1, 0), (2, 2)]));
}

// Controls: these pass before the change as well.

#[test]
fn should_keep_numbers_taken_before_the_rename() {
    // Arrange
    let fixture = used("before", KINDS[0].1);

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            &insert("s.t", 1),
            "ALTER TABLE s.t RENAME TO u",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, Vec::<String>::new());
    let _ = fixture.rows(&insert("s.u", 2));
    assert_eq!(stored(&fixture, "s.u"), numbered(&[(1, 0), (2, 1), (3, 2)]));
}

#[test]
fn should_keep_the_old_sequence_after_a_rolled_back_rename() {
    // Arrange
    let fixture = used("rollback", KINDS[0].1);
    let _ = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE s.t RENAME TO u",
            &insert("s.u", 1),
            "ROLLBACK",
        ],
    );

    // Act
    let inserted = failures(&fixture, &[&insert("s.t", 2)]);

    // Assert
    assert_eq!(inserted, Vec::<String>::new());
    assert_eq!(
        fixture.rows("SELECT pg_get_serial_sequence('s.t', 'id')"),
        [[Value::String("s.t_id_seq".to_owned())]]
    );
}

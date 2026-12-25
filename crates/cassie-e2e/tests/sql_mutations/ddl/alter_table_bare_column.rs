//! `ALTER TABLE` actions written with or without the word `COLUMN` (#2173).
//! Expected values and codes are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    match fixture.execute(sql) {
        Ok(_) => "accepted",
        Err(error) => error.sql_state(),
    }
}

/// Runs every statement and returns those that were refused.
fn refused(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .filter_map(|sql| {
            let error = fixture.execute(sql).err()?;
            Some(format!("{sql}: {error}"))
        })
        .collect()
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// The column names of `table`, in their order.
fn columns(fixture: &SqlFixture, table: &str) -> Vec<Value> {
    fixture
        .rows(&format!(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_name = '{table}' ORDER BY ordinal_position"
        ))
        .into_iter()
        .flatten()
        .collect()
}

fn names(expected: &[&str]) -> Vec<Value> {
    expected.iter().copied().map(text).collect()
}

#[test]
fn should_run_each_column_action_without_the_word_column() {
    // Arrange
    let fixture = sql_fixture(
        "bare-column",
        &[
            "CREATE TABLE bare (id INT PRIMARY KEY, t INT)",
            "INSERT INTO bare VALUES (1, 10)",
        ],
    );

    // Act
    let failures = refused(
        &fixture,
        &[
            "ALTER TABLE bare ADD x INT",
            "ALTER TABLE bare RENAME x TO y",
            "ALTER TABLE bare DROP y",
            "ALTER TABLE bare ALTER t SET DEFAULT 5",
            "ALTER TABLE bare ALTER t TYPE BIGINT",
            "INSERT INTO bare (id) VALUES (2)",
        ],
    );

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    assert_eq!(columns(&fixture, "bare"), names(&["id", "t"]));
    assert_eq!(
        fixture.rows("SELECT id, t::text, pg_typeof(t)::text FROM bare ORDER BY id"),
        vec![
            vec![Value::Int64(1), text("10"), text("bigint")],
            vec![Value::Int64(2), text("5"), text("bigint")],
        ]
    );
}

#[test]
fn should_accept_each_if_clause_with_or_without_the_word_column() {
    // Arrange
    let fixture = sql_fixture(
        "bare-column-if",
        &["CREATE TABLE guarded (id INT PRIMARY KEY, a INT, b INT)"],
    );

    // Act
    let failures = refused(
        &fixture,
        &[
            "ALTER TABLE IF EXISTS guarded ADD IF NOT EXISTS c INT",
            "ALTER TABLE guarded ADD IF NOT EXISTS c TEXT",
            "ALTER TABLE guarded ADD COLUMN IF NOT EXISTS d INT",
            "ALTER TABLE guarded DROP IF EXISTS a",
            "ALTER TABLE guarded DROP IF EXISTS a",
            "ALTER TABLE guarded DROP COLUMN IF EXISTS b CASCADE",
            "ALTER TABLE guarded DROP COLUMN IF EXISTS b",
            "ALTER TABLE guarded DROP c RESTRICT",
            "ALTER TABLE guarded DROP d CASCADE",
            "ALTER TABLE IF EXISTS nothing DROP x",
        ],
    );
    let missing = state(&fixture, "ALTER TABLE guarded DROP a");

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    assert_ne!(missing, "accepted");
    assert_eq!(columns(&fixture, "guarded"), names(&["id"]));
}

#[test]
fn should_keep_a_name_that_begins_like_a_clause_as_a_column_name() {
    // Arrange
    let fixture = sql_fixture(
        "bare-column-prefix",
        &[
            "CREATE TABLE prefixed (id INT, constraint_id INT, total INT, columnar INT, \
             CONSTRAINT _id UNIQUE (id))",
            "INSERT INTO prefixed (id) VALUES (1)",
        ],
    );

    // Act
    let failures = refused(
        &fixture,
        &[
            "ALTER TABLE prefixed ADD columns INT",
            "ALTER TABLE prefixed RENAME total TO sum",
            "ALTER TABLE prefixed RENAME columnar TO kept",
            "ALTER TABLE prefixed DROP constraint_id",
        ],
    );

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    assert_eq!(
        columns(&fixture, "prefixed"),
        names(&["id", "sum", "kept", "columns"])
    );
    assert_eq!(
        state(&fixture, "INSERT INTO prefixed (id) VALUES (1)"),
        "23505"
    );
}

#[test]
fn should_take_a_keyword_as_the_name_of_a_column() {
    // Arrange
    let fixture = sql_fixture("bare-column-keywords", &["CREATE TABLE keyed (id INT)"]);

    // Act
    let failures = refused(
        &fixture,
        &[
            "ALTER TABLE keyed ADD \"column\" INT, ADD \"constraint\" INT, ADD \"primary\" INT, \
             ADD \"to\" INT",
            "ALTER TABLE keyed ADD key INT, ADD type INT, ADD if INT, ADD exists INT, \
             ADD cascade INT",
            "ALTER TABLE keyed ADD \"my col\" INT",
            "ALTER TABLE keyed ALTER \"my col\" SET DEFAULT 3",
            "ALTER TABLE keyed ALTER type TYPE BIGINT",
            "ALTER TABLE keyed RENAME \"column\" TO c",
            "ALTER TABLE keyed RENAME \"constraint\" TO k2",
            "ALTER TABLE keyed DROP \"primary\"",
            "ALTER TABLE keyed DROP if",
            "ALTER TABLE keyed DROP IF EXISTS exists",
            "ALTER TABLE keyed DROP cascade",
            "INSERT INTO keyed (id) VALUES (1)",
        ],
    );

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    assert_eq!(
        columns(&fixture, "keyed"),
        names(&["id", "c", "k2", "to", "key", "type", "my col"])
    );
    assert_eq!(
        fixture.rows("SELECT \"my col\", pg_typeof(type)::text FROM keyed"),
        vec![vec![Value::Int64(3), text("bigint")]]
    );
}

#[test]
fn should_keep_the_meaning_of_the_actions_on_constraints() {
    // Arrange
    let fixture = sql_fixture(
        "bare-column-constraints",
        &["CREATE TABLE held (id INT, t INT)"],
    );

    // Act
    let failures = refused(
        &fixture,
        &[
            "ALTER TABLE held ADD PRIMARY KEY (id)",
            "ALTER TABLE held ADD CONSTRAINT held_t UNIQUE (t)",
            "ALTER TABLE held ADD CHECK (t > 0)",
            "INSERT INTO held VALUES (1, 1)",
        ],
    );
    let duplicate_key = state(&fixture, "INSERT INTO held VALUES (1, 2)");
    let duplicate_value = state(&fixture, "INSERT INTO held VALUES (2, 1)");
    let second_unique = state(&fixture, "ALTER TABLE held ADD UNIQUE (t)");
    let unchanged = columns(&fixture, "held");
    let later = refused(
        &fixture,
        &[
            "ALTER TABLE held ADD FOREIGN KEY (t) REFERENCES held (id)",
            "ALTER TABLE held RENAME CONSTRAINT held_t TO renamed",
            "ALTER TABLE held DROP CONSTRAINT renamed",
            "ALTER TABLE held DROP CONSTRAINT held_t_key",
            "INSERT INTO held VALUES (2, 1)",
            "ALTER TABLE held DROP CONSTRAINT IF EXISTS held_t",
            "ALTER TABLE held RENAME TO moved",
        ],
    );

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    assert_eq!((duplicate_key, duplicate_value), ("23505", "23505"));
    assert_eq!(second_unique, "accepted");
    assert_eq!(unchanged, names(&["id", "t"]));
    assert_eq!(later, Vec::<String>::new());
    assert_eq!(
        fixture.rows("SELECT id, t FROM moved ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(2), Value::Int64(1)],
        ]
    );
}

#[test]
fn should_run_several_column_actions_written_without_the_word_column() {
    // Arrange
    let fixture = sql_fixture(
        "bare-column-several",
        &[
            "CREATE TABLE many (id INT PRIMARY KEY, old INT)",
            "INSERT INTO many VALUES (1, 5)",
        ],
    );

    // Act
    let failures = refused(
        &fixture,
        &[
            "ALTER TABLE many ADD a INT DEFAULT 2, ADD b INT, DROP old, ALTER b SET DEFAULT 4",
            "ALTER TABLE many DROP IF EXISTS nope, ADD z INT",
            "BEGIN",
            "ALTER TABLE many ADD s INT",
            "ALTER TABLE many DROP IF EXISTS s",
            "ALTER TABLE many ADD s INT",
            "ALTER TABLE many RENAME s TO u",
            "COMMIT",
            "INSERT INTO many (id) VALUES (2)",
        ],
    );

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    assert_eq!(
        columns(&fixture, "many"),
        names(&["id", "a", "b", "z", "u"])
    );
    assert_eq!(
        fixture.rows("SELECT id, a, b FROM many ORDER BY id"),
        vec![
            vec![Value::Int64(1), Value::Int64(2), Value::Null],
            vec![Value::Int64(2), Value::Int64(2), Value::Int64(4)],
        ]
    );
}

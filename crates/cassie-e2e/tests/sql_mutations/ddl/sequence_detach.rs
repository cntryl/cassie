//! A sequence detached with `OWNED BY NONE` stays when its column goes, and a
//! column owns only a sequence of its own schema (#2174). Codes are
//! PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// A `SERIAL` column declared with its table, and one added later.
const SERIALS: [(&str, &[&str]); 2] = [
    ("created", &["CREATE TABLE a (id SERIAL, t INT)"]),
    (
        "added",
        &[
            "CREATE TABLE a (t INT)",
            "ALTER TABLE a ADD COLUMN id SERIAL",
        ],
    ),
];

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"));
    }
}

fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    match fixture.execute(sql) {
        Ok(_) => "accepted",
        Err(error) => error.sql_state(),
    }
}

fn sequences(fixture: &SqlFixture) -> usize {
    fixture
        .rows("SELECT relname FROM pg_class WHERE relkind = 'S'")
        .len()
}

fn detached(label: &str, setup: &[&str]) -> SqlFixture {
    let fixture = sql_fixture(&format!("sequence-detach-{label}"), setup);
    run(
        &fixture,
        &[
            "INSERT INTO a (t) VALUES (1)",
            "ALTER SEQUENCE a_id_seq OWNED BY NONE",
        ],
    );
    fixture
}

#[test]
fn should_keep_a_detached_sequence_when_its_column_goes() {
    let removals: [&[&str]; 3] = [
        &["DROP TABLE a"],
        &["ALTER TABLE a DROP COLUMN id"],
        &[
            "BEGIN",
            "ALTER TABLE a RENAME TO b",
            "DROP TABLE b",
            "COMMIT",
        ],
    ];
    for (label, setup) in SERIALS {
        for removal in removals {
            // Arrange
            let fixture = detached(label, setup);

            // Act
            run(&fixture, removal);

            // Assert
            assert_eq!(
                fixture.rows("SELECT nextval('a_id_seq')"),
                vec![vec![Value::Int64(2)]],
                "{label}: {removal:?}"
            );
        }
    }
}

#[test]
fn should_treat_a_detached_sequence_as_owned_by_no_column() {
    for (label, setup) in SERIALS {
        // Arrange
        let fixture = detached(label, setup);

        // Act
        let owner = fixture.rows("SELECT pg_get_serial_sequence('a', 'id')");
        let dropped = state(&fixture, "DROP SEQUENCE a_id_seq");
        run(
            &fixture,
            &[
                "TRUNCATE a RESTART IDENTITY",
                "INSERT INTO a (t) VALUES (2)",
            ],
        );

        // Assert
        assert_eq!(owner, vec![vec![Value::Null]], "{label}");
        assert_eq!(dropped, "2BP01", "{label}");
        assert_eq!(
            fixture.rows("SELECT id FROM a"),
            vec![vec![Value::Int64(2)]],
            "{label}"
        );
    }
}

#[test]
fn should_drop_a_detached_sequence_with_its_new_owner() {
    for (label, setup) in SERIALS {
        // Arrange
        let fixture = detached(label, setup);
        run(
            &fixture,
            &[
                "CREATE TABLE d (id INT)",
                "ALTER SEQUENCE a_id_seq OWNED BY d.id",
                "DROP TABLE a",
            ],
        );
        let kept = sequences(&fixture);

        // Act
        run(&fixture, &["DROP TABLE d"]);

        // Assert
        assert_eq!((kept, sequences(&fixture)), (1, 0), "{label}");
    }
}

#[test]
fn should_refuse_an_owner_in_another_schema() {
    // Arrange
    let fixture = sql_fixture(
        "sequence-detach-schema",
        &[
            "CREATE SCHEMA s2",
            "CREATE TABLE s2.b (id INT)",
            "CREATE TABLE p (id INT)",
            "CREATE SEQUENCE sq",
            "CREATE SEQUENCE s2.sq",
        ],
    );

    // Act
    let states = [
        "ALTER SEQUENCE sq OWNED BY s2.b.id",
        "ALTER SEQUENCE s2.sq OWNED BY p.id",
        "CREATE SEQUENCE other OWNED BY s2.b.id",
        "ALTER SEQUENCE s2.sq OWNED BY s2.b.id",
        "ALTER SEQUENCE IF EXISTS missing OWNED BY s2.b.id",
    ]
    .map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(states, ["55000", "55000", "55000", "accepted", "accepted"]);
}

#[test]
fn should_keep_the_column_of_an_identity_sequence() {
    // Arrange
    let fixture = sql_fixture(
        "sequence-detach-identity",
        &[
            "CREATE TABLE i (id INT GENERATED ALWAYS AS IDENTITY, t INT)",
            "CREATE TABLE d (id INT)",
        ],
    );

    // Act
    let detached = state(&fixture, "ALTER SEQUENCE i_id_seq OWNED BY NONE");
    let moved = state(&fixture, "ALTER SEQUENCE i_id_seq OWNED BY d.id");
    run(&fixture, &["DROP TABLE i"]);

    // Assert
    assert_eq!((detached, moved), ("0A000", "0A000"));
    assert_eq!(sequences(&fixture), 0);
}

#[test]
fn should_keep_the_sequence_of_a_namesake_table() {
    // Arrange
    let fixture = sql_fixture(
        "sequence-detach-namesake",
        &[
            "CREATE SCHEMA s1",
            "CREATE TABLE a (id SERIAL, t INT)",
            "CREATE TABLE s1.a (id SERIAL, t INT)",
        ],
    );

    // Act
    run(&fixture, &["DROP TABLE a"]);
    let inserted = state(&fixture, "INSERT INTO s1.a (t) VALUES (1)");

    // Assert
    assert_eq!(inserted, "accepted");
    assert_eq!(sequences(&fixture), 1);
}

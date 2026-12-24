//! A foreign key between types that PostgreSQL cannot compare is refused with
//! 42804 (#2195). The expected errors are those of PostgreSQL 18.6, under the
//! constraint names that Cassie generates.

use cassie::app::Cassie;
use cassie::catalog::FieldConstraint;
use cassie_runtime::CassieError;

use crate::support_sql as support;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const PARENT: &str = "CREATE TABLE p (id INT PRIMARY KEY, code TEXT UNIQUE, at_day DATE UNIQUE, \
                      amount NUMERIC UNIQUE)";

/// `"ok"`, or the SQLSTATE that `sql` fails with.
fn outcome(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(_) => "ok".to_owned(),
        Err(error) => error.sql_state().to_owned(),
    }
}

/// The message and the detail that `sql` fails with.
fn refusal(fixture: &SqlFixture, sql: &str) -> (String, String) {
    match fixture.execute(sql) {
        Err(CassieError::Diagnostic(diagnostic)) => (
            diagnostic.message.clone(),
            diagnostic.detail.clone().unwrap_or_default(),
        ),
        Err(error) => (error.to_string(), String::new()),
        Ok(_) => ("accepted".to_owned(), String::new()),
    }
}

#[test]
fn should_refuse_a_new_table_with_a_key_between_incomparable_types() {
    // Arrange
    let fixture = sql_fixture("incomparable-keys-create", &[PARENT]);
    let creations = [
        "CREATE TABLE c1 (p_id TEXT REFERENCES p(id))",
        "CREATE TABLE c2 (a INT, p_id TEXT, FOREIGN KEY (p_id) REFERENCES p(id))",
        "CREATE TABLE c3 (p_id UUID REFERENCES p)",
        "CREATE TABLE c4 (p_id NUMERIC REFERENCES p(id))",
        "CREATE TABLE s1 (id INT PRIMARY KEY, boss TEXT REFERENCES s1(id))",
        "CREATE TABLE s2 (id INT PRIMARY KEY, boss TEXT REFERENCES s2)",
    ];

    // Act
    let refused = creations.map(|sql| outcome(&fixture, sql));
    let created = ["c1", "c2", "c3", "c4", "s1", "s2"]
        .map(|table| outcome(&fixture, &format!("SELECT * FROM {table}")));

    // Assert
    assert_eq!(refused, ["42804"; 6]);
    assert_eq!(created, ["42P01"; 6]);
}

#[test]
fn should_refuse_to_add_a_key_between_incomparable_types() {
    // Arrange
    let fixture = sql_fixture(
        "incomparable-keys-add",
        &[PARENT, "CREATE TABLE c (p_id INT)"],
    );
    let additions = [
        "ALTER TABLE c ADD CONSTRAINT k FOREIGN KEY (p_id) REFERENCES p(code)",
        "ALTER TABLE c ADD COLUMN q UUID REFERENCES p",
    ];

    // Act
    let refused = additions.map(|sql| outcome(&fixture, sql));
    let afterwards =
        ["INSERT INTO c (p_id) VALUES (7)", "SELECT q FROM c"].map(|sql| outcome(&fixture, sql));

    // Assert
    assert_eq!(refused, ["42804"; 2]);
    assert_eq!(afterwards, ["ok", "42703"]);
}

#[test]
fn should_name_the_key_columns_in_the_refusal_of_a_foreign_key() {
    // Arrange
    let fixture = sql_fixture("incomparable-keys-detail", &[PARENT]);

    // Act
    let (message, detail) = refusal(&fixture, "CREATE TABLE c (p_id TEXT REFERENCES p(id))");

    // Assert
    assert_eq!(
        message,
        "foreign key constraint \"c_p_id_foreign_key\" cannot be implemented"
    );
    assert_eq!(
        detail,
        "Key columns \"p_id\" of the referencing table and \"id\" of the referenced table \
         are of incompatible types: text and integer."
    );
}

#[test]
fn should_accept_a_foreign_key_between_comparable_types() {
    // Arrange
    let fixture = sql_fixture("comparable-keys", &[PARENT]);
    let creations = [
        "CREATE TABLE c5 (p_id INT REFERENCES p(amount))",
        "CREATE TABLE c6 (p_id BIGINT REFERENCES p, seen TIMESTAMP REFERENCES p(at_day), \
         code VARCHAR(3) REFERENCES p(code))",
        "CREATE TABLE s3 (id INT PRIMARY KEY, boss SMALLINT REFERENCES s3)",
    ];

    // Act
    let results = creations.map(|sql| outcome(&fixture, sql));

    // Assert
    assert_eq!(results, ["ok"; 3]);
}

#[test]
fn should_refuse_a_key_between_two_enum_types() {
    // Arrange
    let fixture = sql_fixture(
        "incomparable-keys-enum",
        &[
            "CREATE TYPE ea AS ENUM ('x', 'y')",
            "CREATE TYPE eb AS ENUM ('x', 'y')",
            "CREATE TABLE pe (k ea PRIMARY KEY)",
        ],
    );

    // Act
    let results = [
        "CREATE TABLE ce (k eb REFERENCES pe)",
        "CREATE TABLE cok (k ea REFERENCES pe)",
        "ALTER TYPE ea ADD VALUE 'z'",
        "CREATE TABLE cok2 (k ea REFERENCES pe)",
    ]
    .map(|sql| outcome(&fixture, sql));

    // Assert
    assert_eq!(results, ["42804", "ok", "ok", "ok"]);
}

#[test]
fn should_open_a_data_directory_that_holds_a_key_between_incomparable_types() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("incomparable-key-restart");
    let open = || {
        let cassie = Cassie::new_with_data_dir(&path).expect("open Cassie");
        cassie.startup().expect("start Cassie");
        cassie
    };
    let cassie = open();
    let session = cassie.create_session("tester", None);
    for sql in [
        PARENT,
        "CREATE TABLE c (p_id TEXT, note TEXT)",
        "INSERT INTO c VALUES ('1', 'kept')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let child = support::canonical_test_collection(&cassie, "c");
    let mut key = FieldConstraint::new("p_id");
    key.references_table = Some(support::canonical_test_collection(&cassie, "p"));
    key.references_field = Some("id".to_owned());
    cassie
        .midge
        .save_constraints(&child, &[key])
        .expect("store a key of an earlier release");
    drop(session);
    drop(cassie);

    // Act
    let cassie = open();
    let session = cassie.create_session("tester", None);
    let results = [
        "SELECT p_id FROM c",
        "ALTER TABLE c ADD COLUMN extra INT",
        "ALTER TABLE c ALTER COLUMN note TYPE VARCHAR(20)",
    ]
    .map(|sql| {
        cassie
            .execute_sql(&session, sql, vec![])
            .map(|result| result.rows().len())
            .map_err(|error| error.sql_state())
    });

    // Assert
    assert_eq!(results, [Ok(1), Ok(0), Ok(0)]);
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(&path);
}

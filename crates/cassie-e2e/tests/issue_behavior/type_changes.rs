//! A type that another session changes while a transaction is open.

use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;

/// Refs #2090.
#[test]
fn should_not_commit_a_composite_value_of_the_old_form_of_its_type() {
    // Arrange
    let fixture = sql_fixture(
        "type-change-composite",
        &[
            "CREATE TYPE addr AS (street TEXT)",
            "CREATE TABLE t (id INT PRIMARY KEY, v addr)",
        ],
    );
    let other = fixture.cassie.create_session("tester", None);
    for sql in ["BEGIN", "INSERT INTO t VALUES (1, ROW('x'))"] {
        assert!(fixture.execute(sql).is_ok(), "{sql}");
    }
    let altered =
        fixture
            .cassie
            .execute_sql(&other, "ALTER TYPE addr ADD ATTRIBUTE zip TEXT", vec![]);
    assert!(altered.is_ok(), "the other session changes the type");

    // Act
    let commit = fixture
        .execute("COMMIT")
        .map(|_| ())
        .map_err(|error| error.sql_state().to_owned());

    // Assert
    let stored = fixture.rows("SELECT CAST(v AS TEXT) FROM t");
    match commit {
        Ok(()) => assert_eq!(stored, vec![vec![Value::String("(x,)".to_owned())]]),
        Err(state) => assert_eq!((state.as_str(), stored.len()), ("40001", 0)),
    }
}

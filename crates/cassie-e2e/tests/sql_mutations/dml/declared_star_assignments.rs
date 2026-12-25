//! `SET (...) = (SELECT * ...)` assigns the declared columns, never the hidden
//! row identity of a table without an `id` column (#2347). The expected rows are
//! those of `PostgreSQL` 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: &[&str] = &[
    "CREATE TABLE g (x TEXT, y TEXT)",
    "INSERT INTO g VALUES ('a', 'b')",
    "CREATE TABLE k (x TEXT, w TEXT)",
    "INSERT INTO k VALUES ('a', 'k')",
    "CREATE TABLE t (n INT PRIMARY KEY, x TEXT, y TEXT, z TEXT)",
    "INSERT INTO t VALUES (1, 'a', 'old', 'z')",
];

fn fixture() -> SqlFixture {
    sql_fixture("declared_star_assignments", SETUP)
}

fn target(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT x, y, z FROM t")
}

fn texts(values: [&str; 3]) -> Vec<Value> {
    values.map(|value| Value::String(value.to_owned())).to_vec()
}

#[test]
fn should_assign_the_declared_columns_of_a_star() {
    // Arrange
    let writes = [
        "UPDATE t SET (x, y) = (SELECT * FROM g)",
        "UPDATE t SET (x, y) = (SELECT g.* FROM g)",
        "UPDATE t SET (x, y) = (SELECT * FROM (SELECT * FROM g) s)",
        "UPDATE t SET (x, y) = (SELECT * FROM g WHERE g.x = t.x)",
        "UPDATE t SET (x, y) = (SELECT * FROM (SELECT * FROM g WHERE g.x = t.x) s)",
        "UPDATE t SET (x, y) = \
         (SELECT * FROM g WHERE EXISTS (SELECT 1 FROM k WHERE k.x = t.x))",
        "INSERT INTO t VALUES (1, 'q', 'q', 'q') \
         ON CONFLICT (n) DO UPDATE SET (x, y) = (SELECT * FROM g)",
        "MERGE INTO t USING (VALUES (1)) s(n) ON t.n = s.n \
         WHEN MATCHED THEN UPDATE SET (x, y) = (SELECT * FROM g)",
    ];

    // Act
    let actual = writes.map(|write| {
        let fixture = fixture();
        let outcome = fixture
            .execute(write)
            .map(|_| target(&fixture))
            .map_err(|error| error.to_string());
        (write, outcome)
    });

    // Assert
    assert_eq!(
        actual,
        writes.map(|write| (write, Ok(vec![texts(["a", "b", "z"])])))
    );
}

#[test]
fn should_refuse_a_star_with_fewer_declared_columns_than_are_assigned() {
    // Arrange
    let writes = [
        "UPDATE t SET (x, y, z) = (SELECT * FROM g)",
        "UPDATE t SET (x, y, z) = (SELECT * FROM (SELECT * FROM g) s)",
        "UPDATE t SET (x, y, z) = (SELECT * FROM g WHERE g.x = t.x)",
        "INSERT INTO t VALUES (1, 'q', 'q', 'q') \
         ON CONFLICT (n) DO UPDATE SET (x, y, z) = (SELECT * FROM g)",
        "MERGE INTO t USING (VALUES (1)) s(n) ON t.n = s.n \
         WHEN MATCHED THEN UPDATE SET (x, y, z) = (SELECT * FROM g)",
    ];

    // Act
    let actual = writes.map(|write| {
        let fixture = fixture();
        let refused = fixture.execute(write).is_err();
        (write, refused, target(&fixture))
    });

    // Assert
    assert_eq!(
        actual,
        writes.map(|write| (write, true, vec![texts(["a", "old", "z"])]))
    );
}

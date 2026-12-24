//! FOREIGN KEY references stay satisfied across `ALTER COLUMN ... TYPE ... USING` rewrites.
use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn parent_child_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE p (id INT PRIMARY KEY)",
            "INSERT INTO p VALUES (1), (2)",
            "CREATE TABLE c (id INT PRIMARY KEY, x INT REFERENCES p(id))",
            "INSERT INTO c VALUES (1, 2)",
        ],
    )
}

#[test]
fn should_refuse_using_rewrite_that_orphans_foreign_key_references() {
    // Arrange
    let child = parent_child_fixture("using-fk-orphan-child");
    let parent = parent_child_fixture("using-fk-orphan-parent");

    // Act
    let child_state = child
        .error("ALTER TABLE c ALTER COLUMN x TYPE BIGINT USING x + 10")
        .sql_state();
    let parent_state = parent
        .error("ALTER TABLE p ALTER COLUMN id TYPE BIGINT USING id + 10")
        .sql_state();
    let child_values = child.rows("SELECT x FROM c");
    let parent_keys = parent.rows("SELECT id FROM p ORDER BY id");
    let parent_child_values = parent.rows("SELECT x FROM c");

    // Assert
    assert_eq!(child_state, "23503", "child rewrite without a parent");
    assert_eq!(child_values, vec![vec![Value::Int64(2)]]);
    assert_eq!(parent_state, "23503", "parent rewrite under a child");
    assert_eq!(
        parent_keys,
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
    assert_eq!(parent_child_values, vec![vec![Value::Int64(2)]]);
}

#[test]
fn should_keep_using_rewrite_whose_foreign_key_references_stay_valid() {
    // Arrange
    let child = parent_child_fixture("using-fk-keep-child");
    let parent = parent_child_fixture("using-fk-keep-parent");

    // Act
    let child_altered = child.execute("ALTER TABLE c ALTER COLUMN x TYPE BIGINT USING x");
    let parent_altered = parent.execute("ALTER TABLE p ALTER COLUMN id TYPE BIGINT USING id");

    // Assert
    assert!(child_altered.is_ok(), "child rewrite keeping references");
    assert!(parent_altered.is_ok(), "parent rewrite keeping references");
    assert_eq!(child.rows("SELECT x FROM c"), vec![vec![Value::Int64(2)]]);
    assert_eq!(
        parent.rows("SELECT id FROM p ORDER BY id"),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
}

//! `TRUNCATE` of a table that the same transaction renamed or altered (#2333).
//! Expected results are PostgreSQL 18.6's.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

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

fn none() -> Vec<String> {
    Vec::new()
}

fn ids(fixture: &SqlFixture, table: &str) -> Vec<Vec<Value>> {
    fixture.rows(&format!("SELECT id FROM {table} ORDER BY id"))
}

fn numbers(values: &[i64]) -> Vec<Vec<Value>> {
    values.iter().map(|id| vec![Value::Int64(*id)]).collect()
}

/// A table `p5` with one row.
fn one_row(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &["CREATE TABLE p5 (id INT)", "INSERT INTO p5 VALUES (1)"],
    )
}

#[test]
fn should_truncate_a_table_renamed_by_the_same_transaction() {
    // Arrange
    let fixture = one_row("truncate-renamed");

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE p5 RENAME TO p6",
            "TRUNCATE p6",
            "INSERT INTO p6 VALUES (7)",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "p6"), numbers(&[7]));
}

#[test]
fn should_truncate_a_table_in_a_schema_renamed_by_the_same_transaction() {
    // Arrange
    let fixture = sql_fixture(
        "truncate-renamed-schema",
        &[
            "CREATE SCHEMA s",
            "CREATE TABLE s.t (id INT)",
            "INSERT INTO s.t VALUES (1)",
        ],
    );

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER SCHEMA s RENAME TO s2",
            "TRUNCATE s2.t",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "s2.t"), numbers(&[]));
}

#[test]
fn should_truncate_a_table_altered_by_the_same_transaction() {
    for change in [
        "ADD COLUMN w INT",
        "ADD COLUMN w INT DEFAULT 5",
        "DROP COLUMN v",
        "RENAME COLUMN v TO w",
        "ALTER COLUMN v TYPE BIGINT USING v::BIGINT",
    ] {
        // Arrange
        let fixture = sql_fixture(
            "truncate-altered",
            &[
                "CREATE TABLE d (id INT, v INT)",
                "INSERT INTO d VALUES (1, 1)",
            ],
        );

        // Act
        let failed = failures(
            &fixture,
            &[
                "BEGIN",
                &format!("ALTER TABLE d {change}"),
                "TRUNCATE d",
                "COMMIT",
            ],
        );

        // Assert
        assert_eq!(failed, none(), "{change}");
        assert_eq!(ids(&fixture, "d"), numbers(&[]), "{change}");
    }
}

#[test]
fn should_truncate_one_table_of_a_swap() {
    // Arrange
    let fixture = sql_fixture(
        "truncate-swapped",
        &[
            "CREATE TABLE s1 (id INT)",
            "INSERT INTO s1 VALUES (1)",
            "CREATE TABLE s2 (id INT)",
            "INSERT INTO s2 VALUES (2)",
            "INSERT INTO s2 VALUES (3)",
        ],
    );

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE s1 RENAME TO s_old",
            "ALTER TABLE s2 RENAME TO s1",
            "ALTER TABLE s_old RENAME TO s2",
            "TRUNCATE s2",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "s1"), numbers(&[2, 3]));
    assert_eq!(ids(&fixture, "s2"), numbers(&[]));
}

#[test]
fn should_truncate_a_table_on_both_sides_of_its_rename() {
    // Arrange
    let fixture = one_row("truncate-twice");

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "TRUNCATE p5",
            "INSERT INTO p5 VALUES (2)",
            "ALTER TABLE p5 RENAME TO p6",
            "TRUNCATE p6",
            "INSERT INTO p6 VALUES (3)",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "p6"), numbers(&[3]));
}

#[test]
fn should_truncate_a_table_that_gets_its_first_name_back() {
    // Arrange
    let fixture = one_row("truncate-renamed-back");

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE p5 RENAME TO p6",
            "TRUNCATE p6",
            "ALTER TABLE p6 RENAME TO p5",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "p5"), numbers(&[]));
}

#[test]
fn should_truncate_a_renamed_table_together_with_its_child() {
    // Arrange
    let fixture = sql_fixture(
        "truncate-renamed-parent",
        &[
            "CREATE TABLE za (id INT PRIMARY KEY)",
            "CREATE TABLE zb (id INT REFERENCES za(id))",
            "INSERT INTO za VALUES (1)",
            "INSERT INTO zb VALUES (1)",
        ],
    );

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE za RENAME TO zc",
            "TRUNCATE zc, zb",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "zc"), numbers(&[]));
    assert_eq!(ids(&fixture, "zb"), numbers(&[]));
}

#[test]
fn should_keep_the_rows_of_a_table_that_takes_the_old_name() {
    // Arrange
    let fixture = one_row("truncate-replaced");

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE p5 RENAME TO p_old",
            "CREATE TABLE p5 (id INT)",
            "INSERT INTO p5 VALUES (5)",
            "TRUNCATE p_old",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "p5"), numbers(&[5]));
    assert_eq!(ids(&fixture, "p_old"), numbers(&[]));
}

// Control: passes without the fix.
#[test]
fn should_truncate_a_table_before_its_rename() {
    // Arrange
    let fixture = one_row("truncate-before-rename");

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "TRUNCATE p5",
            "ALTER TABLE p5 RENAME TO p6",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "p6"), numbers(&[]));
}

// Control: passes without the fix.
#[test]
fn should_keep_the_rows_when_the_truncate_is_rolled_back() {
    // Arrange
    let fixture = one_row("truncate-rolled-back");

    // Act
    let failed = failures(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE p5 RENAME TO p6",
            "SAVEPOINT a",
            "TRUNCATE p6",
            "ROLLBACK TO SAVEPOINT a",
            "COMMIT",
            "BEGIN",
            "ALTER TABLE p6 RENAME TO p7",
            "TRUNCATE p7",
            "ROLLBACK",
        ],
    );

    // Assert
    assert_eq!(failed, none());
    assert_eq!(ids(&fixture, "p6"), numbers(&[1]));
}

// Control: passes without the fix, which refused every such commit.
#[test]
fn should_refuse_the_commit_after_another_session_wrote_to_the_table() {
    // Arrange
    let fixture = one_row("truncate-concurrent-write");
    let other = fixture.cassie.create_session("other", None);
    let started = failures(
        &fixture,
        &["BEGIN", "ALTER TABLE p5 RENAME TO p6", "TRUNCATE p6"],
    );
    fixture
        .cassie
        .execute_sql(&other, "INSERT INTO p5 VALUES (2)", vec![])
        .expect("another session writes to the table");

    // Act
    let refused = fixture.error("COMMIT");

    // Assert
    assert_eq!(started, none());
    assert_eq!(refused.sql_state(), "40001");
    assert_eq!(ids(&fixture, "p5"), numbers(&[1, 2]));
}

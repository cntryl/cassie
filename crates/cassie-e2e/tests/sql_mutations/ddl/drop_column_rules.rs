//! `DROP COLUMN` removes every rule of the column (#2319).

use cassie::app::{Cassie, CassieSession};
use cassie::catalog::FieldConstraint;
use cassie::types::Value;

use super::support_sql::{data_dir, use_local_storage};
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const OK: &str = "ok";

/// `ok`, or the SQLSTATE that a statement fails with, for each of `statements`.
fn outcomes(cassie: &Cassie, session: &CassieSession, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|sql| match cassie.execute_sql(session, sql, vec![]) {
            Ok(_) => OK.to_owned(),
            Err(error) => error.sql_state().to_owned(),
        })
        .collect()
}

fn run(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    outcomes(&fixture.cassie, &fixture.session, statements)
}

fn int(value: i64) -> Value {
    Value::Int64(value)
}

#[test]
fn should_accept_rows_after_a_not_null_column_is_dropped() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-not-null",
        &[
            "CREATE TABLE e (a INT, b INT NOT NULL)",
            "ALTER TABLE e DROP COLUMN b",
        ],
    );

    // Act
    let inserted = run(&fixture, &["INSERT INTO e VALUES (2)"]);

    // Assert
    assert_eq!(inserted, [OK]);
}

#[test]
fn should_accept_rows_after_a_unique_column_with_a_default_is_dropped() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-unique-default",
        &[
            "CREATE TABLE e2 (a INT, b INT UNIQUE DEFAULT 5)",
            "INSERT INTO e2 VALUES (1, 1)",
            "ALTER TABLE e2 DROP COLUMN b",
        ],
    );

    // Act
    let inserted = run(
        &fixture,
        &[
            "INSERT INTO e2 (a) VALUES (2)",
            "INSERT INTO e2 (a) VALUES (3)",
        ],
    );

    // Assert
    assert_eq!(inserted, [OK, OK]);
}

#[test]
fn should_give_a_column_added_again_none_of_the_old_rules() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-added-again",
        &[
            "CREATE TABLE r (a INT, b INT NOT NULL DEFAULT 5 UNIQUE CHECK (b > 0))",
            "ALTER TABLE r DROP COLUMN b",
            "ALTER TABLE r ADD COLUMN b INT",
        ],
    );

    // Act
    let inserted = run(
        &fixture,
        &[
            "INSERT INTO r (a) VALUES (1)",
            "INSERT INTO r VALUES (2, -1)",
            "INSERT INTO r VALUES (3, -1)",
        ],
    );

    // Assert
    assert_eq!(inserted, [OK, OK, OK]);
    assert_eq!(
        fixture.rows("SELECT a, b FROM r ORDER BY a"),
        vec![
            vec![int(1), Value::Null],
            vec![int(2), int(-1)],
            vec![int(3), int(-1)],
        ]
    );
    assert_eq!(
        fixture.rows("SELECT count(*) FROM pg_constraint"),
        vec![vec![int(0)]]
    );
}

#[test]
fn should_start_a_column_that_one_statement_replaces_without_rules() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-replaced",
        &[
            "CREATE TABLE m (a INT, b INT NOT NULL)",
            "ALTER TABLE m DROP COLUMN b, ADD COLUMN b INT",
        ],
    );

    // Act
    let inserted = run(&fixture, &["INSERT INTO m (a) VALUES (1)"]);

    // Assert
    assert_eq!(inserted, [OK]);
}

#[test]
fn should_accept_rows_after_a_column_with_nulls_not_distinct_is_dropped() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-nulls-not-distinct",
        &[
            "CREATE TABLE nn (a INT, b INT UNIQUE NULLS NOT DISTINCT)",
            "ALTER TABLE nn DROP COLUMN b",
        ],
    );

    // Act
    let inserted = run(
        &fixture,
        &["INSERT INTO nn VALUES (1)", "INSERT INTO nn VALUES (2)"],
    );

    // Assert
    assert_eq!(inserted, [OK, OK]);
}

#[test]
fn should_accept_rows_after_generated_columns_are_dropped() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-generated",
        &[
            "CREATE TABLE sr (a INT, s SERIAL, i INT GENERATED ALWAYS AS IDENTITY)",
            "ALTER TABLE sr DROP COLUMN s",
            "ALTER TABLE sr DROP COLUMN i",
            "ALTER TABLE sr ADD COLUMN i INT",
        ],
    );

    // Act
    let inserted = run(
        &fixture,
        &[
            "INSERT INTO sr (a) VALUES (1)",
            "INSERT INTO sr VALUES (2, 100)",
        ],
    );

    // Assert
    assert_eq!(inserted, [OK, OK]);
    assert_eq!(
        fixture.rows("SELECT a, i FROM sr ORDER BY a"),
        vec![vec![int(1), Value::Null], vec![int(2), int(100)]]
    );
}

#[test]
fn should_accept_rows_after_the_primary_key_column_is_dropped() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-primary-key",
        &[
            "CREATE TABLE pk (a INT, id INT PRIMARY KEY)",
            "ALTER TABLE pk DROP COLUMN id",
            "CREATE TABLE tree (id INT PRIMARY KEY, up INT REFERENCES tree(id), v INT)",
            "ALTER TABLE tree DROP COLUMN id CASCADE",
        ],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "INSERT INTO pk VALUES (1)",
            "ALTER TABLE pk ADD CONSTRAINT pk_a PRIMARY KEY (a)",
            "INSERT INTO tree VALUES (77, 1)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK, OK, OK]);
}

#[test]
fn should_drop_a_column_of_a_composite_primary_key_in_a_transaction() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-composite-primary",
        &["CREATE TABLE cq (x INT, y INT, z INT, PRIMARY KEY (x, y))"],
    );

    // Act: the other column of the key stays NOT NULL, as in PostgreSQL.
    let changed = run(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE cq DROP COLUMN x",
            "COMMIT",
            "INSERT INTO cq VALUES (1, 1)",
            "INSERT INTO cq VALUES (1, 2)",
            "INSERT INTO cq VALUES (NULL, 3)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK, OK, OK, OK, OK, "23502"]);
}

#[test]
fn should_drop_a_column_of_a_composite_unique_key_in_a_transaction() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-composite-unique",
        &["CREATE TABLE cu (x INT, y INT, z INT, UNIQUE (x, y))"],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "BEGIN",
            "ALTER TABLE cu DROP COLUMN y",
            "COMMIT",
            "INSERT INTO cu VALUES (1, 1)",
            "INSERT INTO cu VALUES (1, 2)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK, OK, OK, OK, OK]);
}

#[test]
fn should_drop_the_rules_with_a_column_inside_a_transaction() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-in-transaction",
        &["CREATE TABLE tx (a INT, b INT NOT NULL DEFAULT 3 CHECK (b > 0))"],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "BEGIN",
            "INSERT INTO tx VALUES (1, 1)",
            "ALTER TABLE tx DROP COLUMN b",
            "INSERT INTO tx VALUES (2)",
            "COMMIT",
            "INSERT INTO tx VALUES (3)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK, OK, OK, OK, OK, OK]);
    assert_eq!(
        fixture.rows("SELECT a FROM tx ORDER BY a"),
        vec![vec![int(1)], vec![int(2)], vec![int(3)]]
    );
}

#[test]
fn should_keep_the_rules_when_the_column_drop_is_rolled_back() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-rolled-back",
        &[
            "CREATE TABLE tr (a INT, b INT NOT NULL)",
            "BEGIN",
            "ALTER TABLE tr DROP COLUMN b",
            "ROLLBACK",
        ],
    );

    // Act
    let inserted = run(&fixture, &["INSERT INTO tr (a) VALUES (1)"]);

    // Assert
    assert_eq!(inserted, ["23502"]);
}

#[test]
fn should_drop_the_rules_of_a_renamed_column() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-renamed",
        &[
            "CREATE TABLE rn (a INT, b INT NOT NULL)",
            "ALTER TABLE rn RENAME COLUMN b TO c",
            "ALTER TABLE rn DROP COLUMN c",
            "CREATE TABLE rn2 (a INT, b INT NOT NULL, c INT)",
            "ALTER TABLE rn2 DROP COLUMN b",
            "ALTER TABLE rn2 RENAME COLUMN c TO b",
        ],
    );

    // Act
    let inserted = run(
        &fixture,
        &[
            "INSERT INTO rn VALUES (1)",
            "INSERT INTO rn2 VALUES (1, NULL)",
        ],
    );

    // Assert
    assert_eq!(inserted, [OK, OK]);
}

#[test]
fn should_refuse_to_drop_a_column_whose_sequence_a_copied_default_uses() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-copied-default",
        &[
            "CREATE TABLE src (id SERIAL, v INT)",
            "CREATE TABLE cp (LIKE src INCLUDING DEFAULTS)",
        ],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "ALTER TABLE src DROP COLUMN id",
            "INSERT INTO cp (v) VALUES (1)",
            "INSERT INTO src (v) VALUES (1)",
        ],
    );

    // Assert
    assert_eq!(changed, ["2BP01", OK, OK]);
}

#[test]
fn should_drop_the_default_of_another_column_with_a_cascade() {
    // Arrange
    let fixture = sql_fixture(
        "drop-rules-cascaded-default",
        &[
            "CREATE TABLE same (id SERIAL, w INT, v INT)",
            "ALTER TABLE same ALTER COLUMN w SET DEFAULT nextval('same_id_seq')",
        ],
    );

    // Act
    let changed = run(
        &fixture,
        &[
            "ALTER TABLE same DROP COLUMN id",
            "ALTER TABLE same DROP COLUMN id CASCADE",
            "INSERT INTO same (v) VALUES (1)",
        ],
    );

    // Assert
    assert_eq!(changed, ["2BP01", OK, OK]);
    assert_eq!(
        fixture.rows("SELECT w, v FROM same"),
        vec![vec![Value::Null, int(1)]]
    );
}

fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = Cassie::new_with_data_dir(path).expect("open");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

/// Runs `setup`, then writes the records of `column` that `DROP COLUMN` of an
/// older version left behind.
fn leave_rules(path: &str, setup: &[&str], table: &str, column: &str) {
    let (cassie, session) = open(path);
    for sql in setup {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let mut left = FieldConstraint::new(column);
    left.not_null = true;
    left.unique = true;
    left.default_value = Some(serde_json::json!(5));
    cassie
        .midge
        .save_constraints(table, &[left])
        .expect("leave the records");
}

#[test]
fn should_accept_rows_in_a_table_that_kept_the_rules_of_a_dropped_column() {
    // Arrange
    use_local_storage();
    let path = data_dir("drop-rules-left-behind");
    leave_rules(
        &path,
        &[
            "CREATE TABLE kept (a INT, b INT)",
            "ALTER TABLE kept DROP COLUMN b",
        ],
        "kept",
        "b",
    );

    // Act: the column is added again in a transaction, then the database is
    // opened once more.
    let (cassie, session) = open(&path);
    let before = outcomes(
        &cassie,
        &session,
        &[
            "INSERT INTO kept VALUES (1)",
            "INSERT INTO kept VALUES (2)",
            "BEGIN",
            "ALTER TABLE kept ADD COLUMN b INT",
            "COMMIT",
            "INSERT INTO kept VALUES (3, NULL)",
        ],
    );
    drop((cassie, session));
    let (cassie, session) = open(&path);
    let after = outcomes(&cassie, &session, &["INSERT INTO kept (a) VALUES (4)"]);
    let rows = cassie
        .execute_sql(&session, "SELECT a, b FROM kept ORDER BY a", vec![])
        .expect("rows")
        .rows()
        .to_vec();

    // Assert
    assert_eq!(before, [OK, OK, OK, OK, OK, OK]);
    assert_eq!(after, [OK]);
    assert_eq!(
        rows,
        (1..=4)
            .map(|a| vec![int(a), Value::Null])
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_keep_old_rules_off_a_column_renamed_to_the_dropped_name() {
    // Arrange
    use_local_storage();
    let path = data_dir("drop-rules-left-behind-rename");
    leave_rules(
        &path,
        &[
            "CREATE TABLE kept (a INT, b INT, c INT)",
            "ALTER TABLE kept DROP COLUMN b",
        ],
        "kept",
        "b",
    );

    // Act
    let (cassie, session) = open(&path);
    let changed = outcomes(
        &cassie,
        &session,
        &[
            "ALTER TABLE kept RENAME COLUMN c TO b",
            "INSERT INTO kept VALUES (1, NULL)",
            "INSERT INTO kept VALUES (2, NULL)",
        ],
    );

    // Assert
    assert_eq!(changed, [OK, OK, OK]);
    let _ = std::fs::remove_dir_all(path);
}

/// An older version could add the column again before an upgrade. Its records
/// cannot be told from those of the new column, so they stay in force.
#[test]
fn should_keep_the_rules_of_a_column_that_has_a_dropped_name() {
    // Arrange
    use_local_storage();
    let path = data_dir("drop-rules-live-again");
    {
        let (cassie, session) = open(&path);
        for sql in [
            "CREATE TABLE k (a INT, b INT)",
            "ALTER TABLE k DROP COLUMN b",
            "ALTER TABLE k ADD COLUMN b INT NOT NULL",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }
    }

    // Act
    let (cassie, session) = open(&path);
    let inserted = outcomes(&cassie, &session, &["INSERT INTO k (a) VALUES (1)"]);

    // Assert
    assert_eq!(inserted, ["23502"]);
    let _ = std::fs::remove_dir_all(path);
}

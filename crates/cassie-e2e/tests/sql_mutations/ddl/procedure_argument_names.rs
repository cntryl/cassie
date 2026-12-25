//! A procedure body names its arguments (#2338). As in PostgreSQL 18.6 a name
//! is the column where a query level has one and the argument otherwise, and
//! `procedure.argument` reaches an argument that a column hides.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const ACCOUNTS: [&str; 3] = [
    "CREATE TABLE acc (k INT PRIMARY KEY, total INT)",
    "INSERT INTO acc (k, total) VALUES (1, 30), (2, 20), (3, 10)",
    "CREATE TABLE log (v INT)",
];

/// Creates the procedures and calls each statement of `calls`.
fn run(fixture: &SqlFixture, procedures: &[&str], calls: &[&str]) {
    for sql in procedures.iter().chain(calls) {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

fn integers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_insert_the_arguments_a_body_names() {
    // Arrange
    let fixture = sql_fixture(
        "argument-names-insert",
        &["CREATE TABLE noted (id INT PRIMARY KEY, note TEXT)"],
    );

    // Act
    run(
        &fixture,
        &["CREATE PROCEDURE na(a INT, b TEXT) AS \
           \"INSERT INTO noted (id, note) VALUES (a + 1, upper(b))\""],
        &["CALL na(4, 'five')"],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT id, note FROM noted"),
        vec![vec![Value::Int64(5), Value::String("FIVE".to_owned())]]
    );
}

#[test]
fn should_update_the_rows_an_argument_names() {
    // Arrange
    let fixture = sql_fixture("argument-names-update", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &["CREATE PROCEDURE bump(wanted INT, amount INT) AS \
           \"UPDATE acc SET total = total + amount WHERE k = wanted\""],
        &["CALL bump(2, 5)"],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT k, total FROM acc ORDER BY k"),
        integers(&[&[1, 30], &[2, 25], &[3, 10]])
    );
}

#[test]
fn should_delete_the_rows_an_argument_names() {
    // Arrange
    let fixture = sql_fixture("argument-names-delete", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &["CREATE PROCEDURE wipe(wanted INT) AS \"DELETE FROM acc WHERE k = wanted\""],
        &["CALL wipe(3)"],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT k FROM acc ORDER BY k"),
        integers(&[&[1], &[2]])
    );
}

#[test]
fn should_read_the_arguments_in_a_query_of_the_body() {
    // Arrange
    let fixture = sql_fixture("argument-names-query", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &[
            "CREATE PROCEDURE copy_over(shift INT, above INT, most INT) AS \
           \"INSERT INTO log (v) \
           SELECT k + shift FROM acc WHERE k > above ORDER BY k LIMIT most\"",
        ],
        &["CALL copy_over(100, 1, 1)"],
    );

    // Assert
    assert_eq!(fixture.rows("SELECT v FROM log"), integers(&[&[102]]));
}

#[test]
fn should_compute_a_query_body_from_its_argument() {
    // Arrange
    let fixture = sql_fixture("argument-names-select", &[]);
    run(
        &fixture,
        &["CREATE PROCEDURE computed(a INT) AS \"SELECT 1 / a\""],
        &[],
    );

    // Act
    let by_one = fixture
        .execute("CALL computed(1)")
        .map(|result| result.command().to_owned());
    let by_zero = fixture.execute("CALL computed(0)");

    // Assert
    assert_eq!(
        by_one.map_err(|error| error.to_string()),
        Ok("CALL".to_owned())
    );
    assert_eq!(by_zero.expect_err("division by zero").sql_state(), "22012");
}

#[test]
fn should_reach_a_hidden_argument_through_the_procedure_name() {
    // Arrange
    let fixture = sql_fixture("argument-names-qualified", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &[
            "CREATE PROCEDURE credit(total INT) AS \
             \"UPDATE acc SET total = total + credit.total WHERE k = 1\"",
            "CREATE PROCEDURE drop_row(k INT) AS \"DELETE FROM acc WHERE k = drop_row.k\"",
        ],
        &["CALL credit(7)", "CALL drop_row(2)"],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT k, total FROM acc ORDER BY k"),
        integers(&[&[1, 37], &[3, 10]])
    );
}

#[test]
fn should_pass_an_argument_on_to_a_called_procedure() {
    // Arrange
    let fixture = sql_fixture("argument-names-nested", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &[
            "CREATE PROCEDURE inner_log(x INT) AS \"INSERT INTO log (v) VALUES ($1)\"",
            "CREATE PROCEDURE outer_log(x INT) AS \"CALL inner_log(x + 1)\"",
        ],
        &["CALL outer_log(40)"],
    );

    // Assert
    assert_eq!(fixture.rows("SELECT v FROM log"), integers(&[&[41]]));
}

#[test]
fn should_name_arguments_in_a_conflict_update() {
    // Arrange
    let fixture = sql_fixture("argument-names-conflict", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &["CREATE PROCEDURE put(wanted INT, amount INT) AS \
           \"INSERT INTO acc (k, total) VALUES (wanted, amount) \
           ON CONFLICT (k) DO UPDATE SET total = acc.total + amount\""],
        &["CALL put(1, 4)", "CALL put(9, 4)"],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT k, total FROM acc ORDER BY k"),
        integers(&[&[1, 34], &[2, 20], &[3, 10], &[9, 4]])
    );
}

// Control: the column hides the argument, in the query itself and from a
// subquery of it.
#[test]
fn should_read_a_column_before_an_argument_of_its_name() {
    // Arrange
    let fixture = sql_fixture("argument-names-column", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &[
            "CREATE PROCEDURE keep(total INT) AS \"UPDATE acc SET total = total + 1 WHERE k = 1\"",
            "CREATE PROCEDURE pick(k INT) AS \
             \"INSERT INTO log (v) \
             SELECT (SELECT max(other.total) FROM acc other WHERE other.k = k) \
             FROM acc a WHERE a.k = 1\"",
        ],
        &["CALL keep(500)", "CALL pick(2)"],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT total FROM acc WHERE k = 1"),
        integers(&[&[31]])
    );
    assert_eq!(fixture.rows("SELECT v FROM log"), integers(&[&[31]]));
}

// Control: a sort key that names an output column stays that column.
#[test]
fn should_sort_by_the_output_column_an_argument_shares_a_name_with() {
    // Arrange
    let fixture = sql_fixture("argument-names-output", &ACCOUNTS);

    // Act
    run(
        &fixture,
        &["CREATE PROCEDURE lowest(v INT) AS \
           \"INSERT INTO log (v) SELECT total AS v FROM acc ORDER BY v LIMIT 1\""],
        &["CALL lowest(99)"],
    );

    // Assert
    assert_eq!(fixture.rows("SELECT v FROM log"), integers(&[&[10]]));
}

// Control: a body of an earlier version writes `$1`, and its `id` is the row
// identity of a table without such a column, whatever the argument is called.
#[test]
fn should_keep_the_row_identity_beside_a_numbered_parameter() {
    // Arrange
    let fixture = sql_fixture(
        "argument-names-identity",
        &[
            "CREATE TABLE plain (v INT)",
            "INSERT INTO plain (v) VALUES (1), (2)",
            "CREATE PROCEDURE by_identity(id TEXT) AS \"DELETE FROM plain WHERE id = $1\"",
        ],
    );
    let Some(Value::String(identity)) = fixture
        .rows("SELECT id FROM plain WHERE v = 1")
        .into_iter()
        .flatten()
        .next()
    else {
        panic!("the row identity is text");
    };

    // Act
    run(&fixture, &[], &[&format!("CALL by_identity('{identity}')")]);

    // Assert
    assert_eq!(fixture.rows("SELECT v FROM plain"), integers(&[&[2]]));
}

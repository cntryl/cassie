//! A statement that names a parameter it has no value for is refused with
//! `42P02` before it reads or changes anything (#2228). The expected answers are
//! those of PostgreSQL 18.6.

use cassie::types::Value;
use cassie_runtime::CassieError;

use crate::support_pgwire as wire;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const MISSING: &str = "42P02";

const TABLE: [&str; 2] = [
    "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
    "INSERT INTO t VALUES (1, 10), (2, 20)",
];

const HELD: &str = "SELECT id, v FROM t ORDER BY id";

/// Rows written as `id:v`.
fn rows(text: &str) -> Rows {
    text.split(' ')
        .map(|row| row.split(':').map(|value| Some(value.to_owned())).collect())
        .collect()
}

fn missing_for(statements: &[&str]) -> Vec<Option<String>> {
    vec![Some(MISSING.to_owned()); statements.len()]
}

async fn seeded(session: &mut WireSession, more: &[&str]) {
    for sql in TABLE.iter().chain(more) {
        session.rows(sql).await;
    }
}

/// Sends each statement as a simple query against `t` (1:10, 2:20) and returns
/// the error codes and the rows the table holds afterwards.
fn refusals(setup: &[&str], statements: &[&str]) -> (Vec<Option<String>>, Rows) {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seeded(&mut session, setup).await;
        let mut codes = Vec::new();
        for sql in statements {
            codes.push(wire::error_code(&session.frames(sql).await));
        }
        (codes, session.rows(HELD).await)
    })
}

#[test]
fn should_refuse_a_simple_write_given_a_parameter_without_a_value() {
    // Arrange
    let statements = [
        "UPDATE t SET v = $1 WHERE id = 1",
        "DELETE FROM t WHERE v = $1 OR $1 IS NULL",
        "INSERT INTO t (id, v) VALUES (3, $1)",
        "INSERT INTO t SELECT 3, $1",
        "MERGE INTO t USING (SELECT 1 AS id) s ON s.id = t.id \
         WHEN MATCHED THEN UPDATE SET v = $1",
        "WITH w AS (SELECT 1 AS id) UPDATE t SET v = $1 FROM w WHERE t.id = w.id",
    ];

    // Act
    let (codes, held) = refusals(&[], &statements);

    // Assert
    assert_eq!(codes, missing_for(&statements));
    assert_eq!(held, rows("1:10 2:20"));
}

#[test]
fn should_refuse_a_simple_read_given_a_parameter_without_a_value() {
    // Arrange
    let statements = [
        "SELECT $1::int + 1",
        "SELECT $2::int",
        "SELECT id FROM t WHERE v = $1",
        "EXPLAIN SELECT $1::int",
        "EXPLAIN UPDATE t SET v = $1",
        "COPY (SELECT $1::int) TO STDOUT",
    ];

    // Act
    let (codes, held) = refusals(&[], &statements);

    // Assert
    assert_eq!(codes, missing_for(&statements));
    assert_eq!(held, rows("1:10 2:20"));
}

#[test]
fn should_refuse_arguments_given_a_parameter_without_a_value() {
    // Arrange
    let setup = [
        "PREPARE setv(int) AS UPDATE t SET v = $1",
        "CREATE PROCEDURE putv(x INT) AS \"UPDATE t SET v = $1\"",
    ];
    let statements = ["EXECUTE setv($1)", "CALL putv($1)"];

    // Act
    let (codes, held) = refusals(&setup, &statements);

    // Assert
    assert_eq!(codes, missing_for(&statements));
    assert_eq!(held, rows("1:10 2:20"));
}

#[test]
fn should_create_nothing_given_a_definition_that_names_a_parameter() {
    // Arrange
    let statements = [
        "CREATE TABLE c AS SELECT $1::int AS x",
        "CREATE TABLE c AS SELECT $1::int AS x WITH NO DATA",
        "CREATE VIEW w AS SELECT $1::int AS x",
    ];

    // Act
    let (codes, names_taken) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        let mut codes = Vec::new();
        for sql in statements {
            codes.push(wire::error_code(&session.frames(sql).await));
        }
        let mut names_taken = Vec::new();
        for sql in ["CREATE TABLE c (id INT)", "CREATE TABLE w (id INT)"] {
            names_taken.push(wire::error_code(&session.frames(sql).await));
        }
        (codes, names_taken)
    });

    // Assert
    assert_eq!(codes, missing_for(&statements));
    assert_eq!(names_taken, [None, None]);
}

#[test]
fn should_refuse_a_cursor_given_a_parameter_without_a_value() {
    // Arrange
    let declare = "DECLARE c CURSOR FOR SELECT $1::int";

    // Act
    let code = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("BEGIN").await;
        wire::error_code(&session.frames(declare).await)
    });

    // Assert
    assert_eq!(code.as_deref(), Some(MISSING));
}

#[test]
fn should_refuse_a_filtered_import_given_a_parameter_in_its_condition() {
    // Arrange
    let copy = "COPY t FROM STDIN WHERE v = $1";

    // Act
    let frames = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seeded(&mut session, &[]).await;
        session.frames(copy).await
    });

    // Assert
    assert_eq!(wire::error_code(&frames).as_deref(), Some(MISSING));
    assert!(
        !frames.iter().any(|(tag, _)| *tag == b'G'),
        "no data may be asked for"
    );
}

#[test]
fn should_roll_back_a_batch_given_a_later_statement_without_a_value() {
    // Arrange
    let batch = ["INSERT INTO t VALUES (3, 30); UPDATE t SET v = $1"];

    // Act
    let (codes, held) = refusals(&[], &batch);

    // Assert
    assert_eq!(codes, missing_for(&batch));
    assert_eq!(held, rows("1:10 2:20"));
}

#[test]
fn should_report_the_failed_transaction_given_a_parameter_without_a_value() {
    // Arrange
    let statement = "SELECT $1::int";

    // Act
    let code = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("BEGIN").await;
        session.frames("SELECT 1 / 0").await;
        wire::error_code(&session.frames(statement).await)
    });

    // Assert
    assert_eq!(code.as_deref(), Some("25P02"));
}

#[test]
fn should_run_statements_given_dollars_that_are_not_parameters() {
    // Arrange
    let setup = [
        "PREPARE addone(int) AS SELECT $1 + 1",
        "PREPARE echo(text) AS SELECT $1",
        "CREATE PROCEDURE rawv(x INT) AS UPDATE t SET v = $1",
        "CREATE TABLE a$1 (id INT)",
        "CREATE VIEW lit AS SELECT '$1' AS a",
        "CREATE TABLE \"$1\" AS SELECT 1 AS a WITH NO DATA",
        "CREATE TABLE \"$2\" AS SELECT 2 AS a",
    ];
    let queries = [
        "SELECT '$1' AS a, $$$2$$ AS b /* $3 */ -- $4",
        "EXECUTE addone(1)",
        "EXECUTE echo('costs $1')",
        "SELECT a FROM lit",
        "SELECT a FROM \"$2\"",
    ];

    // Act
    let (answers, held) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seeded(&mut session, &setup).await;
        let mut answers = Vec::new();
        for sql in queries {
            answers.push(session.rows(sql).await);
        }
        session.rows("CALL rawv(8)").await;
        (answers, session.rows(HELD).await)
    });

    // Assert
    assert_eq!(
        answers,
        [
            rows("$1:$2"),
            rows("2"),
            vec![vec![Some("costs $1".to_owned())]],
            rows("$1"),
            rows("2"),
        ]
    );
    assert_eq!(held, rows("1:8 2:8"));
}

#[test]
fn should_keep_a_null_given_a_bound_parameter_sent_as_null() {
    // Arrange
    let update = "UPDATE t SET v = $1 WHERE id = $2";

    // Act
    let (code, held) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seeded(&mut session, &[]).await;
        let frames = session
            .exchange(vec![
                wire::parse_frame_with_types("", update, &[23, 23]),
                wire::bind_frame_with_formats("", "", &[0], &[None, Some(b"1")], &[]),
                wire::execute_frame(""),
                wire::sync_frame(),
            ])
            .await;
        (wire::error_code(&frames), session.rows(HELD).await)
    });

    // Assert
    assert_eq!(code, None);
    assert_eq!(
        held,
        [
            vec![Some("1".to_owned()), None],
            vec![Some("2".to_owned()), Some("20".to_owned())],
        ]
    );
}

#[test]
fn should_keep_the_protocol_error_given_too_few_bound_values() {
    // Arrange
    let query = "SELECT $1::int";

    // Act
    let frames = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .exchange(vec![
                wire::parse_frame("", query),
                wire::describe_statement_frame(""),
                wire::bind_frame("", "", &[]),
                wire::sync_frame(),
            ])
            .await
    });

    // Assert
    assert_eq!(wire::error_code(&frames).as_deref(), Some("08P01"));
    assert!(
        frames.iter().any(|(tag, _)| *tag == b't'),
        "a statement is described without values"
    );
}

fn embedded(label: &str) -> SqlFixture {
    sql_fixture(label, &TABLE)
}

fn held_values(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows(HELD)
}

/// The SQLSTATE and message of a refused call.
fn refusal<T>(result: Result<T, CassieError>) -> (&'static str, String) {
    match result {
        Ok(_) => ("ran", String::new()),
        Err(error) => (error.sql_state(), error.to_string()),
    }
}

fn no_parameter(number: usize) -> (&'static str, String) {
    (MISSING, format!("there is no parameter ${number}"))
}

#[test]
fn should_refuse_embedded_sql_given_too_few_values() {
    // Arrange
    let fixture = embedded("missing-values-embedded");

    // Act
    let none = refusal(fixture.execute("DELETE FROM t WHERE v = $1 OR $1 IS NULL"));
    let short = refusal(fixture.cassie.execute_sql(
        &fixture.session,
        "UPDATE t SET v = $2 WHERE id = $1",
        vec![Value::Int64(1)],
    ));

    // Assert
    assert_eq!([none, short], [no_parameter(1), no_parameter(2)]);
    assert_eq!(
        held_values(&fixture),
        [
            [Value::Int64(1), Value::Int64(10)],
            [Value::Int64(2), Value::Int64(20)],
        ]
    );
}

#[test]
fn should_keep_a_null_given_an_embedded_null_value() {
    // Arrange
    let fixture = embedded("missing-values-null");

    // Act
    let result = fixture.cassie.execute_sql(
        &fixture.session,
        "UPDATE t SET v = $1 WHERE id = $2",
        vec![Value::Null, Value::Int64(1)],
    );

    // Assert
    result.expect("a NULL is a value");
    assert_eq!(
        held_values(&fixture),
        [
            [Value::Int64(1), Value::Null],
            [Value::Int64(2), Value::Int64(20)],
        ]
    );
}

#[test]
fn should_refuse_a_rest_request_given_a_parameter() {
    // Arrange
    let fixture = embedded("missing-values-rest");
    let body = br#"{"sql": "UPDATE t SET v = $1"}"#;

    // Act
    let executed = refusal(cassie::rest::query::execute(&fixture.cassie, "root", body));
    let explained = refusal(cassie::rest::query::explain(&fixture.cassie, "root", body));

    // Assert
    assert_eq!([executed, explained], [no_parameter(1), no_parameter(1)]);
    assert_eq!(
        held_values(&fixture),
        [
            [Value::Int64(1), Value::Int64(10)],
            [Value::Int64(2), Value::Int64(20)],
        ]
    );
}

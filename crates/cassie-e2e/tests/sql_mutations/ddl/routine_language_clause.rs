//! `LANGUAGE SQL` in `CREATE FUNCTION` and `CREATE PROCEDURE` (#2227). As in
//! PostgreSQL 18.6 the clauses after the arguments come in any order, a quoted
//! language name keeps its case and another language is refused.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const TABLE: &str = "CREATE TABLE lg (v INT)";

fn state(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(_) => "created".to_owned(),
        Err(error) => error.sql_state().to_owned(),
    }
}

#[test]
fn should_create_a_function_that_names_its_language() {
    // Arrange
    let fixture = sql_fixture("routine-language-function", &[]);
    let definitions = [
        "CREATE FUNCTION lf1() RETURNS INT LANGUAGE SQL STABLE AS 'SELECT 1'",
        "CREATE FUNCTION lf2() RETURNS INT STABLE LANGUAGE SQL AS 'SELECT 2'",
        "CREATE FUNCTION lf3() RETURNS INT language sql AS $$SELECT 3$$",
        "CREATE FUNCTION lf4() RETURNS INT LANGUAGE 'sql' AS 'SELECT 4'",
        "CREATE FUNCTION lf5() RETURNS INT AS 'SELECT 5' LANGUAGE \"sql\"",
        "CREATE FUNCTION lf6() RETURNS INT AS $$ SELECT 6; $$ STABLE LANGUAGE Sql",
        "CREATE FUNCTION lf7() RETURNS INT AS 'SELECT 7' LANGUAGE sql IMMUTABLE",
    ];

    // Act
    let created = definitions.map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(created, ["created"; 7].map(str::to_owned));
    assert_eq!(
        fixture.rows("SELECT lf1(), lf2(), lf3(), lf4(), lf5(), lf6(), lf7()"),
        vec![(1..=7).map(Value::Int64).collect::<Vec<_>>()]
    );
}

#[test]
fn should_create_a_procedure_that_names_its_language() {
    // Arrange
    let fixture = sql_fixture("routine-language-procedure", &[TABLE]);
    let definitions = [
        "CREATE PROCEDURE lp1() LANGUAGE SQL AS 'INSERT INTO lg (v) VALUES (1)'",
        "CREATE PROCEDURE lp2() LANGUAGE SQL AS $$INSERT INTO lg (v) VALUES (2)$$",
        "CREATE PROCEDURE lp3() AS $$\n  INSERT INTO lg (v) VALUES (3);\n$$ LANGUAGE sql",
        "CREATE PROCEDURE lp4() AS 'INSERT INTO lg (v) VALUES (4)' LANGUAGE 'sql'",
        "CREATE OR REPLACE PROCEDURE lp5() LANGUAGE \"sql\" AS 'INSERT INTO lg (v) VALUES (5)'",
    ];

    // Act
    let created = definitions.map(|sql| state(&fixture, sql));
    for procedure in ["lp1", "lp2", "lp3", "lp4", "lp5"] {
        fixture
            .execute(&format!("CALL {procedure}()"))
            .unwrap_or_else(|error| panic!("{procedure}: {error}"));
    }

    // Assert
    assert_eq!(created, ["created"; 5].map(str::to_owned));
    assert_eq!(
        fixture.rows("SELECT v FROM lg ORDER BY v"),
        (1..=5)
            .map(|value| vec![Value::Int64(value)])
            .collect::<Vec<_>>()
    );
}

#[test]
fn should_refuse_another_language() {
    // Arrange
    let fixture = sql_fixture("routine-language-other", &[TABLE]);
    let definitions = [
        "CREATE FUNCTION lf() RETURNS INT LANGUAGE plpgsql AS 'SELECT 1'",
        "CREATE FUNCTION lf() RETURNS INT AS 'SELECT 1' LANGUAGE c",
        "CREATE PROCEDURE lp() LANGUAGE plpgsql AS 'DELETE FROM lg'",
        "CREATE FUNCTION lf() RETURNS INT LANGUAGE nosuch AS 'SELECT 1'",
        "CREATE PROCEDURE lp() LANGUAGE 'SQL' AS 'DELETE FROM lg'",
    ];

    // Act
    let states = definitions.map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(
        states,
        ["0A000", "0A000", "0A000", "42704", "42704"].map(str::to_owned)
    );
}

#[test]
fn should_refuse_a_clause_written_twice() {
    // Arrange
    let fixture = sql_fixture("routine-language-twice", &[TABLE]);
    let definitions = [
        "CREATE FUNCTION lf() RETURNS INT LANGUAGE sql LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION lf() RETURNS INT STABLE LANGUAGE sql AS 'SELECT 1' IMMUTABLE",
        // A procedure has no volatility.
        "CREATE PROCEDURE lp() LANGUAGE sql STABLE AS 'DELETE FROM lg'",
    ];

    // Act
    let states = definitions.map(|sql| state(&fixture, sql));

    // Assert
    assert_eq!(states, ["42601", "42601", "42P13"].map(str::to_owned));
}

#[test]
fn should_read_doubled_quotes_in_a_procedure_body() {
    // Arrange
    let fixture = sql_fixture("routine-language-quotes", &["CREATE TABLE words (w TEXT)"]);

    // Act
    fixture
        .execute("CREATE PROCEDURE say() LANGUAGE sql AS 'INSERT INTO words (w) VALUES (''hi'')'")
        .expect("create");
    fixture.execute("CALL say()").expect("call");

    // Assert
    assert_eq!(
        fixture.rows("SELECT w FROM words"),
        vec![vec![Value::String("hi".to_owned())]]
    );
}

#[test]
fn should_show_the_language_in_the_catalogs() {
    // Arrange
    let fixture = sql_fixture(
        "routine-language-catalog",
        &[
            "CREATE TABLE lg (v INT)",
            "CREATE FUNCTION shown_f() RETURNS INT AS \"1\"",
            "CREATE PROCEDURE shown_p() AS 'DELETE FROM lg'",
        ],
    );

    // Act
    let rows = fixture.rows(
        "SELECT p.proname, l.lanname FROM pg_catalog.pg_proc p \
         JOIN pg_catalog.pg_language l ON l.oid = p.prolang \
         WHERE p.proname LIKE 'shown%' ORDER BY p.proname",
    );

    // Assert
    let text = |value: &str| Value::String(value.to_owned());
    assert_eq!(
        rows,
        vec![
            vec![text("shown_f"), text("sql")],
            vec![text("shown_p"), text("sql")],
        ]
    );
}

// Control: the bodies that an unnamed language already takes stay as they are.
#[test]
fn should_keep_a_body_written_without_a_language() {
    // Arrange
    let fixture = sql_fixture("routine-language-none", &[TABLE]);

    // Act
    fixture
        .execute("CREATE FUNCTION plain(x INT) RETURNS INT AS \"x * 2\"")
        .expect("function");
    fixture
        .execute("CREATE PROCEDURE quoted() AS 'INSERT INTO lg (v) VALUES (1)'")
        .expect("single quoted");
    fixture
        .execute("CREATE PROCEDURE unquoted() AS INSERT INTO lg (v) VALUES (2)")
        .expect("unquoted");
    fixture.execute("CALL quoted()").expect("call quoted");
    fixture.execute("CALL unquoted()").expect("call unquoted");

    // Assert
    assert_eq!(fixture.rows("SELECT plain(3)"), vec![vec![Value::Int64(6)]]);
    assert_eq!(
        fixture.rows("SELECT v FROM lg ORDER BY v"),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
}

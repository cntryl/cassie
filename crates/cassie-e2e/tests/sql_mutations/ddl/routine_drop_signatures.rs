//! `DROP FUNCTION` and `DROP PROCEDURE` take the argument types of the routine,
//! as in PostgreSQL 18.6 (#2159). Expected values are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// The SQLSTATE of the error `sql` raises.
fn state(fixture: &SqlFixture, sql: &str) -> String {
    fixture.error(sql).sql_state().to_owned()
}

fn function_exists(fixture: &SqlFixture, call: &str) -> bool {
    fixture.execute(call).is_ok()
}

#[test]
fn should_drop_a_function_named_with_an_empty_argument_list() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-empty",
        &["CREATE FUNCTION fk() RETURNS INT AS '5'"],
    );

    // Act
    fixture
        .execute("DROP FUNCTION IF EXISTS fk()")
        .expect("drop");

    // Assert
    assert!(!function_exists(&fixture, "SELECT fk()"));
}

#[test]
fn should_drop_a_function_named_with_its_argument_types() {
    // Arrange
    let cases = [
        ("x INT", "int"),
        ("x INT", "x integer"),
        ("x INT", "IN x int4"),
        (
            "x VARCHAR(10), y NUMERIC(10,2)",
            "character varying, decimal",
        ),
        (
            "x DOUBLE PRECISION, y TIMESTAMP WITH TIME ZONE",
            "float8, timestamptz",
        ),
        ("x INT[]", "integer[]"),
    ];
    let fixture = sql_fixture("routine-drop-types", &[]);

    for (index, (declared, dropped)) in cases.into_iter().enumerate() {
        fixture
            .execute(&format!(
                "CREATE FUNCTION f{index}({declared}) RETURNS INT AS '1'"
            ))
            .expect("create");

        // Act
        fixture
            .execute(&format!("DROP FUNCTION f{index}({dropped})"))
            .unwrap_or_else(|error| panic!("drop of ({declared}) as ({dropped}): {error}"));

        // Assert
        assert_eq!(state(&fixture, &format!("DROP FUNCTION f{index}")), "42883");
    }
}

#[test]
fn should_refuse_argument_types_that_no_function_has() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-unfit",
        &["CREATE FUNCTION fa(x INT) RETURNS INT AS 'x'"],
    );
    let statements = [
        "DROP FUNCTION fa(text)",
        "DROP FUNCTION fa()",
        "DROP FUNCTION fa(int, int)",
        "DROP FUNCTION nothing(int)",
        "DROP FUNCTION nothing",
    ];

    // Act
    let states = statements.map(|sql| state(&fixture, sql));
    let kept = fixture.rows("SELECT fa(7)");

    // Assert
    assert_eq!(states, statements.map(|_| "42883".to_owned()));
    assert_eq!(kept, vec![vec![Value::Int64(7)]]);
}

// Control: `IF EXISTS` keeps a function whose argument types differ.
#[test]
fn should_keep_a_function_of_other_types_under_if_exists() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-other-types",
        &["CREATE FUNCTION fa(x INT) RETURNS INT AS 'x'"],
    );
    let statements = [
        "DROP FUNCTION IF EXISTS fa(text)",
        "DROP FUNCTION IF EXISTS fa()",
        "DROP FUNCTION IF EXISTS fa(nosuchtype)",
        "DROP FUNCTION IF EXISTS nothing(int)",
        "DROP FUNCTION IF EXISTS nothing",
    ];

    // Act
    let failures = statements
        .into_iter()
        .filter(|sql| fixture.execute(sql).is_err())
        .collect::<Vec<_>>();
    let kept = fixture.rows("SELECT fa(7)");

    // Assert
    assert_eq!(failures, Vec::<&str>::new());
    assert_eq!(kept, vec![vec![Value::Int64(7)]]);
}

#[test]
fn should_drop_every_function_of_a_list() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-list",
        &[
            "CREATE FUNCTION fa(x INT) RETURNS INT AS 'x'",
            "CREATE FUNCTION fb() RETURNS INT AS '1'",
            "CREATE FUNCTION fc() RETURNS INT AS '1'",
        ],
    );

    // Act
    fixture
        .execute("DROP FUNCTION fa(int), fb(), fc")
        .expect("drop");

    // Assert
    assert!(!function_exists(&fixture, "SELECT fa(1)"));
    assert!(!function_exists(&fixture, "SELECT fb()"));
    assert!(!function_exists(&fixture, "SELECT fc()"));
}

#[test]
fn should_keep_every_function_of_a_list_when_one_is_missing() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-list-missing",
        &["CREATE FUNCTION fb() RETURNS INT AS '1'"],
    );

    // Act
    let missing = state(&fixture, "DROP FUNCTION fb(), nothing");

    // Assert
    assert_eq!(missing, "42883");
    assert!(function_exists(&fixture, "SELECT fb()"));
}

#[test]
fn should_drop_a_function_with_restrict() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-restrict",
        &["CREATE FUNCTION fb() RETURNS INT AS '1'"],
    );

    // Act
    fixture
        .execute("DROP FUNCTION fb() RESTRICT")
        .expect("drop");

    // Assert
    assert!(!function_exists(&fixture, "SELECT fb()"));
}

#[test]
fn should_keep_a_function_that_a_view_calls_when_named_with_its_types() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-view",
        &[
            "CREATE FUNCTION fa(x INT) RETURNS INT AS 'x'",
            "CREATE VIEW caller AS SELECT fa(1) AS n",
        ],
    );

    // Act
    let dependent = state(&fixture, "DROP FUNCTION IF EXISTS fa(int)");
    let kept = fixture.rows("SELECT n FROM caller");

    // Assert
    assert_eq!(dependent, "2BP01");
    assert_eq!(kept, vec![vec![Value::Int64(1)]]);
}

// A domain is its own type in a signature, apart from its base type.
#[test]
fn should_tell_a_domain_argument_from_its_base_type() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-domain",
        &[
            "CREATE DOMAIN posint AS INT CHECK (VALUE > 0)",
            "CREATE FUNCTION fd(x posint) RETURNS INT AS 'x'",
        ],
    );

    // Act
    let base_type = state(&fixture, "DROP FUNCTION fd(int)");
    fixture.execute("DROP FUNCTION fd(posint)").expect("drop");

    // Assert
    assert_eq!(base_type, "42883");
    assert_eq!(state(&fixture, "DROP FUNCTION fd"), "42883");
}

#[test]
fn should_drop_a_procedure_named_with_its_argument_types() {
    // Arrange
    let fixture = sql_fixture("routine-drop-procedure", &["CREATE TABLE lg (v INT)"]);
    let drops = [
        ("a INT", "DROP PROCEDURE p(int)"),
        ("a INT", "DROP PROCEDURE IF EXISTS p(a integer)"),
        ("", "DROP PROCEDURE p()"),
        ("", "DROP PROCEDURE p() CASCADE"),
    ];

    for (declared, drop) in drops {
        fixture
            .execute(&format!(
                "CREATE PROCEDURE p({declared}) AS 'INSERT INTO lg (v) VALUES (1)'"
            ))
            .expect("create");

        // Act
        fixture
            .execute(drop)
            .unwrap_or_else(|error| panic!("{drop}: {error}"));

        // Assert
        assert_eq!(state(&fixture, "DROP PROCEDURE p"), "42883");
    }
}

#[test]
fn should_refuse_argument_types_that_no_procedure_has() {
    // Arrange
    let fixture = sql_fixture(
        "routine-drop-procedure-unfit",
        &[
            "CREATE TABLE lg (v INT)",
            "CREATE PROCEDURE p(a INT) AS 'INSERT INTO lg (v) VALUES ($1)'",
        ],
    );

    // Act
    let states = [
        state(&fixture, "DROP PROCEDURE p()"),
        state(&fixture, "DROP PROCEDURE p(text)"),
    ];
    fixture
        .execute("DROP PROCEDURE IF EXISTS p(text)")
        .expect("skip");
    fixture.execute("CALL p(3)").expect("the procedure stays");

    // Assert
    assert_eq!(states, ["42883".to_owned(), "42883".to_owned()]);
    assert_eq!(
        fixture.rows("SELECT v FROM lg"),
        vec![vec![Value::Int64(3)]]
    );
}

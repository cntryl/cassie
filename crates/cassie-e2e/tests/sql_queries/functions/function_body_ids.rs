//! A bare `id` in a subquery of a function body reads the nearest declared
//! column, and then an argument of that name, never a hidden row identity that
//! would take its place (#2226). The expected rows are those of `PostgreSQL`
//! 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn id_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE parent (id INT PRIMARY KEY, v INT)",
            "CREATE TABLE child (parent_id INT, w INT)",
            "INSERT INTO parent VALUES (1, 1), (2, 2), (3, 3)",
            "INSERT INTO child VALUES (1, 1), (2, 2)",
        ],
    )
}

/// Creates each function as `name(arguments) RETURNS kind` with its body.
fn create_functions(fixture: &SqlFixture, functions: &[(&str, &str, &str)]) {
    for (signature, kind, body) in functions {
        let sql = format!("CREATE FUNCTION {signature} RETURNS {kind} STABLE AS '{body}'");
        fixture.execute(&sql).expect(&sql);
    }
}

fn read(fixture: &SqlFixture, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    fixture
        .execute(sql)
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

fn one(value: Value) -> Result<Vec<Vec<Value>>, String> {
    Ok(vec![vec![value]])
}

const KIDS: (&str, &str, &str) = (
    "kids(a INT)",
    "BIGINT",
    "(SELECT count(*) FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id))",
);

#[test]
fn should_read_the_outer_id_column_in_a_function_body() {
    // Arrange
    let fixture = id_fixture("function_body_outer_id");
    create_functions(
        &fixture,
        &[
            KIDS,
            (
                "matched(a INT)",
                "BOOLEAN",
                "EXISTS (SELECT 1 FROM parent WHERE EXISTS \
                 (SELECT 1 FROM child WHERE parent_id = id AND w = a))",
            ),
            (
                "greatest_kids(a INT)",
                "BIGINT",
                "(SELECT count(*) FROM parent WHERE \
                 (SELECT max(w) FROM child WHERE parent_id = id) = v)",
            ),
            ("through(a INT)", "BIGINT", "kids(a) + 0"),
            (
                "aliased(a INT)",
                "BIGINT",
                "(SELECT count(*) FROM parent p WHERE p.v IN \
                 (SELECT w FROM child WHERE parent_id = id))",
            ),
            (
                "shadowed(id INT)",
                "BIGINT",
                "(SELECT count(*) FROM parent WHERE EXISTS \
                 (SELECT 1 FROM child WHERE parent_id = id))",
            ),
        ],
    );
    let cases = [
        ("SELECT kids(1)", Value::Int64(2)),
        ("SELECT matched(2)", Value::Bool(true)),
        ("SELECT matched(9)", Value::Bool(false)),
        ("SELECT greatest_kids(0)", Value::Int64(2)),
        ("SELECT through(1)", Value::Int64(2)),
        ("SELECT aliased(1)", Value::Int64(2)),
        ("SELECT shadowed(9)", Value::Int64(2)),
        (
            "SELECT count(*) FROM parent WHERE kids(id) = 2",
            Value::Int64(3),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| read(&fixture, sql));
    let written = read(&fixture, "UPDATE parent SET v = kids(1) WHERE id = 3").map(|_| ());
    let updated = read(&fixture, "SELECT v FROM parent WHERE id = 3");

    // Assert
    for ((sql, expected), result) in cases.into_iter().zip(results) {
        assert_eq!(result, one(expected), "{sql}");
    }
    assert_eq!(written, Ok(()));
    assert_eq!(updated, one(Value::Int64(2)));
}

#[test]
fn should_read_an_argument_named_id_where_no_column_has_the_name() {
    // Arrange
    let fixture = id_fixture("function_body_argument_id");
    create_functions(
        &fixture,
        &[
            (
                "children(id INT)",
                "BIGINT",
                "(SELECT count(*) FROM child WHERE parent_id = id)",
            ),
            (
                "heaviest(id INT)",
                "INT",
                "(SELECT max(w) FROM child WHERE parent_id = id)",
            ),
            (
                "has_child(id INT)",
                "BOOLEAN",
                "EXISTS (SELECT 1 FROM child WHERE parent_id = id)",
            ),
            (
                "two_deep(id INT)",
                "BIGINT",
                "(SELECT count(*) FROM child c WHERE c.parent_id IN \
                 (SELECT w FROM child WHERE parent_id = id))",
            ),
        ],
    );
    let cases = [
        ("SELECT children(1)", Value::Int64(1)),
        ("SELECT children(7)", Value::Int64(0)),
        ("SELECT heaviest(2)", Value::Int64(2)),
        ("SELECT has_child(1)", Value::Bool(true)),
        ("SELECT has_child(7)", Value::Bool(false)),
        ("SELECT two_deep(2)", Value::Int64(1)),
        (
            "SELECT count(*) FROM parent WHERE has_child(id)",
            Value::Int64(2),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| read(&fixture, sql));

    // Assert
    for ((sql, expected), result) in cases.into_iter().zip(results) {
        assert_eq!(result, one(expected), "{sql}");
    }
}

#[test]
fn should_prefer_a_column_over_an_argument_named_id() {
    // Arrange
    let fixture = id_fixture("function_body_column_first");
    create_functions(
        &fixture,
        &[
            (
                "matching(id INT)",
                "BIGINT",
                "(SELECT count(*) FROM parent WHERE v = id)",
            ),
            (
                "second(id INT)",
                "INT",
                "(SELECT v FROM parent WHERE id = 2)",
            ),
            ("next(id INT)", "INT", "id + 1"),
        ],
    );
    let cases = [
        ("SELECT matching(1)", Value::Int64(3)),
        ("SELECT second(9)", Value::Int64(2)),
        ("SELECT next(2)", Value::Int64(3)),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| read(&fixture, sql));

    // Assert
    for ((sql, expected), result) in cases.into_iter().zip(results) {
        assert_eq!(result, one(expected), "{sql}");
    }
}

//! A function body reads tables and views. The `WITH` queries of the statement
//! that calls the function are not among them. The expected rows are those of
//! `PostgreSQL` 18.6.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use crate::support_sql_script::{sql, Database};

fn scope_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
            "INSERT INTO src VALUES (1, 10), (2, 20)",
            "INSERT INTO s VALUES (1, 100)",
            "CREATE FUNCTION top_s(a INT) RETURNS INT STABLE AS '(SELECT max(v) FROM s)'",
            "CREATE FUNCTION top_plus(a INT) RETURNS INT STABLE \
             AS '(SELECT max(v) + a FROM s)'",
            "CREATE FUNCTION calls_top(a INT) RETURNS INT STABLE AS 'top_s(a) + 1'",
            "CREATE FUNCTION holds_top(a INT) RETURNS BOOLEAN STABLE \
             AS 'EXISTS (SELECT 1 FROM s WHERE v = 100)'",
            "CREATE VIEW top_view AS WITH s AS (SELECT id, v FROM src) \
             SELECT top_s(1) AS x, v FROM s",
        ],
    )
}

fn numbers(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().copied().map(Value::Int64).collect())
        .collect()
}

#[test]
fn should_read_the_table_rather_than_a_with_query_in_a_function_body() {
    // Arrange
    let fixture = scope_fixture("function_body_queries");
    let statements: [(&str, &[&[i64]]); 11] = [
        (
            "WITH s AS (SELECT id, v FROM src) SELECT top_s(1), v FROM s ORDER BY v",
            &[&[100, 10], &[100, 20]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) \
             SELECT v FROM s WHERE top_s(1) = 100 ORDER BY v",
            &[&[10], &[20]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) \
             SELECT v, (SELECT top_s(s.id)) FROM s ORDER BY v",
            &[&[10, 100], &[20, 100]],
        ),
        (
            "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 3) \
             SELECT n, top_s(n) FROM s ORDER BY n",
            &[&[1, 100], &[2, 100], &[3, 100]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) \
             SELECT top_s(1) UNION ALL SELECT v FROM s ORDER BY 1",
            &[&[10], &[20], &[100]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) SELECT top_plus(id) FROM s ORDER BY 1",
            &[&[101], &[102]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) SELECT calls_top(1), v FROM s ORDER BY v",
            &[&[101, 10], &[101, 20]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) SELECT max(top_s(1) + v) FROM s",
            &[&[120]],
        ),
        (
            "WITH s AS (SELECT id, v FROM src) SELECT v FROM s ORDER BY top_s(1) - v",
            &[&[20], &[10]],
        ),
        (
            "SELECT x, v FROM top_view ORDER BY v",
            &[&[100, 10], &[100, 20]],
        ),
        ("SELECT top_s(1) FROM src s ORDER BY 1", &[&[100], &[100]]),
    ];

    // Act
    let rows = statements.map(|(sql, _)| fixture.rows(sql));
    let exists =
        fixture.rows("WITH s AS (SELECT id, v FROM src) SELECT holds_top(1), v FROM s ORDER BY v");

    // Assert
    for ((sql, expected), rows) in statements.iter().zip(rows) {
        assert_eq!(rows, numbers(expected), "{sql}");
    }
    assert_eq!(
        exists,
        vec![
            vec![Value::Bool(true), Value::Int64(10)],
            vec![Value::Bool(true), Value::Int64(20)],
        ]
    );
}

#[test]
fn should_read_the_table_in_a_function_that_a_write_calls() {
    // Arrange
    let fixture = scope_fixture("function_body_writes");
    fixture
        .execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)")
        .expect("create the target");
    let writes = [
        "WITH s AS (SELECT id, v FROM src) INSERT INTO t SELECT id, top_s(1) FROM s",
        "WITH s AS (SELECT id, v FROM src) INSERT INTO t VALUES (3, top_s(1)), (4, 1)",
        "WITH s AS (SELECT id, v FROM src) UPDATE t SET v = top_s(1) + 1 WHERE id = 2",
        "WITH s AS (SELECT id, v FROM src) DELETE FROM t WHERE id = 4 AND v < top_s(1)",
    ];

    // Act
    for sql in writes {
        fixture.execute(sql).expect(sql);
    }
    let returned = fixture.rows(
        "WITH s AS (SELECT id, v FROM src) \
         UPDATE t SET v = 5 WHERE id = 3 RETURNING top_s(1)",
    );
    let aliased = fixture.rows("UPDATE t AS s SET v = top_s(1) WHERE s.id = 3 RETURNING id, v");
    let rows = fixture.rows("SELECT id, v FROM t ORDER BY id");

    // Assert
    assert_eq!(returned, numbers(&[&[100]]));
    assert_eq!(aliased, numbers(&[&[3, 100]]));
    assert_eq!(rows, numbers(&[&[1, 100], &[2, 101], &[3, 100]]));
}

/// Refs #2772.
#[test]
fn should_refuse_numbered_arguments_in_function_bodies() {
    // Arrange
    let fixture = crate::support_sql_fixture::sql_fixture(
        "function_body_numbered",
        &["CREATE TABLE numbered (a INT)"],
    );
    let create = |body: &str| {
        fixture
            .execute(&format!(
                "CREATE FUNCTION twice(x INT) RETURNS INT IMMUTABLE AS '{body}'"
            ))
            .map_err(|error| error.to_string())
    };

    // Act
    let errors = [
        "$1 * 2",
        "(SELECT count(*) FROM numbered WHERE a = $1)",
        "length(''$1'') + $2",
    ]
    .map(|body| create(body).err());
    let named = create("x * 2 + length(''$1'')").map(|_| ());

    // Assert
    for (error, number) in errors.into_iter().zip([1, 1, 2]) {
        let error = error.expect("refused body");
        assert!(
            error.contains(&format!("parameter ${number} in the body")),
            "{error}"
        );
    }
    assert_eq!(named, Ok(()));
}

/// Versions before the refusal stored such functions. Refs #2772.
#[test]
fn should_refuse_a_stored_function_with_numbered_arguments_inside_another() {
    // Arrange
    let fixture = crate::support_sql_fixture::sql_fixture(
        "function_body_stored",
        &[
            "CREATE TABLE numbers (v INT)",
            "INSERT INTO numbers VALUES (7)",
            "CREATE FUNCTION old1(x INT) RETURNS INT IMMUTABLE AS 'x * 2'",
            "CREATE FUNCTION old2(x INT) RETURNS INT IMMUTABLE AS 'old1(x) + 1'",
            "CREATE VIEW over_old AS SELECT old2(v) AS v FROM numbers",
            "CREATE FUNCTION fine(x INT) RETURNS INT IMMUTABLE AS 'x + 1'",
        ],
    );
    let catalog = &fixture.cassie.catalog;
    let mut stored = catalog.get_function("old1").expect("function");
    "$1 * 2".clone_into(&mut stored.body);
    catalog.register_function(stored);

    // Act
    let errors = [
        "SELECT old1(7)",
        "SELECT old2(7)",
        "UPDATE numbers SET v = old2(v)",
        "SELECT * FROM over_old",
    ]
    .map(|sql| fixture.error(sql).to_string());
    let fine = fixture.rows("SELECT fine(v) FROM numbers");

    // Assert
    for error in errors {
        assert!(error.contains("parameter $1 in the body"), "{error}");
    }
    assert_eq!(fine, [[Value::Int64(8)]]);
}

/// The rows are those of `PostgreSQL` 19. Refs #2771.
#[test]
fn should_call_a_user_function_named_like_a_keyword_by_its_quoted_name() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE FUNCTION "end"(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 9'"#,
        r#"CREATE FUNCTION "select"(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 5'"#,
        r#"CREATE FUNCTION outer_end(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE
           AS 'SELECT "end"(x) + 1'"#,
        r#"CREATE VIEW over_end AS SELECT "end"(2) AS v"#,
    ]);
    let script = [
        sql(r#"SELECT "end"(1), public."end"(2), "select"(1), outer_end(1)"#)
            .returns(&["10|11|6|11"]),
        sql(r#"SELECT "end"($1)"#).bind(&["4"]).returns(&["13"]),
        sql("SELECT v FROM over_end").returns(&["11"]),
        sql(r#"SELECT q."end" FROM (SELECT "end"(1)) q"#).returns(&["10"]),
        sql(r#"SELECT "offset"(1)"#).fails("42883"),
        sql(r#"SELECT "End"(1)"#).fails("42883"),
        sql(r#"CREATE FUNCTION "End"(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x + 1'"#)
            .succeeds(),
        sql(r#"SELECT "End"(1), public."End"(1), "end"(1)"#).returns(&["2|2|10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

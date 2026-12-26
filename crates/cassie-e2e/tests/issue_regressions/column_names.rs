//! Open issues about column names: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2166.
#[test]
fn should_name_function_columns_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT COALESCE(1, 2)")
            .names(&["coalesce"])
            .types(&[23])
            .returns(&["1"]),
        sql("SELECT trim('a')")
            .names(&["btrim"])
            .types(&[25])
            .returns(&["a"]),
        sql("SELECT GREATEST(1, 2)")
            .names(&["greatest"])
            .types(&[23])
            .returns(&["2"]),
        sql("CREATE TABLE c AS SELECT ARRAY[1]").completes("SELECT 1"),
        sql("SELECT column_name FROM information_schema.columns WHERE table_name = 'c'")
            .returns(&["array"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2166.
#[test]
fn should_call_a_function_whose_quoted_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE FUNCTION "MixedFn"() RETURNS INT AS '7'"#]);
    let script = [
        sql(r#"SELECT "MixedFn"()"#).returns(&["7"]),
        sql(r#"SELECT public."MixedFn"()"#).returns(&["7"]),
        sql("SELECT mixedfn()").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2204.
#[test]
fn should_name_the_column_of_a_whole_row_after_its_alias() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT x FROM (SELECT 1) x(a)")
            .names(&["x"])
            .returns(&["(1)"]),
        sql("SELECT x FROM (SELECT 1, 2) x(a, b)")
            .names(&["x"])
            .returns(&["(1,2)"]),
        sql("SELECT row_to_json(q) FROM (SELECT x FROM (SELECT 1) x(a)) q")
            .returns(&[r#"{"x":{"a":1}}"#]),
        sql("SELECT row_to_json(q) FROM (SELECT x FROM (SELECT 1, 2) x(a, b)) q")
            .returns(&[r#"{"x":{"a":1,"b":2}}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2280.
#[test]
fn should_name_a_function_column_in_small_letters() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE nov (id INT)",
        "INSERT INTO nov VALUES (1), (2)",
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0)",
        "CREATE VIEW vm AS SELECT MAX(id) FROM nov",
        "CREATE TABLE ct AS SELECT COUNT(*) FROM nov",
    ]);
    let script = [
        sql("SELECT max FROM vm").returns(&["2"]),
        sql("SELECT count FROM ct").returns(&["2"]),
        sql("UPDATE held SET v = q.count FROM (SELECT COUNT(*) FROM nov) q").completes("UPDATE 1"),
        sql("SELECT v FROM held").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2380.
#[test]
fn should_name_unaliased_expressions_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n INT, g TEXT)",
        "INSERT INTO t VALUES (1, 5, 'a')",
    ]);
    let script = [
        sql("SELECT Upper(g), CASE WHEN n > 5 THEN 1 ELSE n END FROM t")
            .names(&["upper", "n"])
            .types(&[25, 23])
            .returns(&["A|5"]),
        sql("UPDATE t SET n = n RETURNING ARRAY[1]")
            .names(&["array"])
            .types(&[1007])
            .returns(&["{1}"]),
        sql("SELECT pg_catalog.upper(g) FROM t")
            .names(&["upper"])
            .types(&[25])
            .returns(&["A"]),
        sql("SELECT upper(g) FROM t ORDER BY upper").returns(&["A"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2380.
#[test]
fn should_name_unaliased_expressions_in_views_as_well_as_new_tables() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n INT, g TEXT)",
        "INSERT INTO t VALUES (1, 5, 'a')",
    ]);
    let script = [
        sql("CREATE VIEW uv AS SELECT Upper(g), CASE WHEN n > 5 THEN 1 ELSE n END, ARRAY[1] FROM t").completes("CREATE VIEW"),
        sql("SELECT * FROM uv").names(&["upper", "n", "array"]).returns(&["A|5|{1}"]),
        sql("CREATE TABLE ut AS SELECT Upper(g), CASE WHEN n > 5 THEN 1 ELSE n END, ARRAY[1] FROM t").completes("SELECT 1"),
        sql("SELECT * FROM ut").names(&["upper", "n", "array"]).returns(&["A|5|{1}"]),
        sql("UPDATE t SET n = n RETURNING ARRAY[$1::int]").bind(&["7"]).names(&["array"]).returns(&["{7}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

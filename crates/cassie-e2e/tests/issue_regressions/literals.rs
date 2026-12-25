//! Open issues about literals: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2303.
#[test]
fn should_read_a_quoted_literal_as_the_type_of_the_other_operand() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, flags BOOLEAN[], b BOOLEAN)",
        "INSERT INTO t VALUES (1, '{t,f}', true)",
    ]);
    let script = [
        sql("SELECT array_position(flags, 't') FROM t").returns(&["1"]),
        sql("SELECT NULLIF(b, 't') FROM t").returns(&["NULL"]),
        sql("SELECT id FROM t WHERE flags @> '{t}'").returns(&["1"]),
        sql("SELECT id FROM t WHERE b = 'maybe'").fails("22P02"),
        sql("SELECT id FROM t WHERE (id = 1) = ANY($1)")
            .bind(&["{t}"])
            .parameter_types(&[1000])
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2481.
#[test]
fn should_read_a_quoted_array_of_a_select_by_the_type_of_its_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE ca (id INT, ia INT[])"]);
    let script = [
        sql("INSERT INTO ca (id, ia) SELECT 2, '{3,4}'").completes("INSERT 0 1"),
        sql("SELECT id, ia FROM ca").returns(&["2|{3,4}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2517.
#[test]
fn should_read_a_quoted_literal_in_coalesce_as_the_type_of_the_other_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, j JSON, jb JSONB, ia INT[], d DATE, u UUID, n \
         NUMERIC, b BOOLEAN)",
        "INSERT INTO t(id) VALUES (1)",
    ]);
    let script = [
        sql("SELECT coalesce(json_agg(id) FILTER (WHERE id > 5), '[]') FROM t").returns(&["[]"]),
        sql("SELECT coalesce(array_agg(id), '{}') FROM t WHERE false").returns(&["{}"]),
        sql("SELECT coalesce(jsonb_object_agg(id, id), '{}') FROM t WHERE false").returns(&["{}"]),
        sql(
            "SELECT coalesce(jb, '[]'), coalesce(ia, '{}'), coalesce(d, '2026-01-01'), \
             coalesce(n, '1.5'), coalesce(b, 't') FROM t",
        )
        .returns(&["[]|{}|2026-01-01|1.5|t"]),
        sql("SELECT CASE WHEN id = 2 THEN j ELSE '[]' END FROM t").returns(&["[]"]),
        sql("SELECT coalesce(n, 'abc') FROM t").fails("22P02"),
        sql(
            "SELECT o.id, (SELECT coalesce(json_agg(x), '[]') FROM (SELECT i.id FROM t i WHERE \
             i.id = o.id) x) FROM t o",
        )
        .returns(&[r#"1|[{"id":1}]"#]),
        sql("UPDATE t SET jb = coalesce(jb, '[]') || '[2]', ia = coalesce(ia, '{}') || 3")
            .completes("UPDATE 1"),
        sql("SELECT jb, ia FROM t").returns(&["[2]|{3}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2522.
#[test]
fn should_convert_a_quoted_array_of_a_select_to_the_type_of_the_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE w (n INT, ia INT[])"]);
    let script = [
        sql("INSERT INTO w (n, ia) SELECT 1, '{1,2}'").completes("INSERT 0 1"),
        sql("SELECT ia FROM w").returns(&["{1,2}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2541.
#[test]
fn should_accept_plain_text_for_a_bytea_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE av (id INT PRIMARY KEY, b BYTEA)"]);
    let script = [
        sql("INSERT INTO av VALUES (1, '')").completes("INSERT 0 1"),
        sql("INSERT INTO av VALUES (2, 'abc')").completes("INSERT 0 1"),
        sql("INSERT INTO av VALUES (3, ''::bytea)").completes("INSERT 0 1"),
        sql("UPDATE av SET b = '' WHERE id = 3").completes("UPDATE 1"),
        sql("COPY av FROM STDIN")
            .copy_input("4\tabc\n")
            .completes("COPY 1"),
        sql("SELECT id, b FROM av ORDER BY id").returns(&[
            "1|\\x",
            "2|\\x616263",
            "3|\\x",
            "4|\\x616263",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2549.
#[test]
fn should_read_a_quoted_literal_in_arithmetic_as_a_number() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE lu (id INT PRIMARY KEY, n INT)",
        "INSERT INTO lu VALUES (1, 5), (2, 6)",
    ]);
    let script = [
        sql("UPDATE lu SET n = n + '1' WHERE id = 1 RETURNING *").returns(&["1|6"]),
        sql("INSERT INTO lu VALUES (3, '2' * 4) RETURNING *").returns(&["3|8"]),
        sql("DELETE FROM lu WHERE n + '1' IS NULL").completes("DELETE 0"),
        sql("SELECT '1' + 1").returns(&["2"]),
        sql("SELECT 10 - '-1'").returns(&["11"]),
        sql("SELECT id, n FROM lu ORDER BY id").returns(&["1|6", "2|6", "3|8"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2564.
#[test]
fn should_compare_the_result_of_power_with_a_quoted_number() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, f DOUBLE PRECISION, m NUMERIC(10,2))",
        "INSERT INTO t VALUES (1, 4, 4, 4)",
    ]);
    let script = [
        sql(
            "SELECT power(n, 2) = '16', power(f, 2) = '16', power(m, 2) = '16', n ^ 2 = '16' \
             FROM t",
        )
        .returns(&["t|t|t|t"]),
        sql("SELECT id FROM t WHERE power(n, 2) IN ('16', '25')").returns(&["1"]),
        sql("SELECT id FROM t WHERE power(n, 2) BETWEEN '10' AND '20'").returns(&["1"]),
        sql("SELECT id FROM t GROUP BY id HAVING power(max(n), 2) = '16'").returns(&["1"]),
        sql("SELECT CASE WHEN power(2, 3) = '8' THEN 'yes' ELSE 'no' END").returns(&["yes"]),
        sql("SELECT pow(2, 3) = 'bad'").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2564.
#[test]
fn should_accept_the_short_name_of_power() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("SELECT pow(2, 3)").returns(&["8"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2591.
#[test]
fn should_accept_a_quoted_number_in_limit() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1), (2), (3)",
    ]);
    let script = [
        sql("SELECT id FROM t ORDER BY id LIMIT '2' OFFSET '1'").returns(&["2", "3"]),
        sql("SELECT id FROM t ORDER BY id LIMIT '2'::int").returns(&["1", "2"]),
        sql("SELECT id FROM t ORDER BY id LIMIT CAST('2' AS bigint)").returns(&["1", "2"]),
        sql("SELECT id FROM t ORDER BY id FETCH FIRST '1' ROWS ONLY").returns(&["1"]),
        sql("SELECT id FROM t ORDER BY id LIMIT '1' + 1").returns(&["1", "2"]),
        sql("SELECT id FROM t ORDER BY id LIMIT 'x'").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2592.
#[test]
fn should_accept_a_quoted_number_as_the_count_of_a_text_function() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, s TEXT)",
        "INSERT INTO t VALUES (1, 5, 'abc'), (2, 9, 'xyz')",
    ]);
    let script = [
        sql("SELECT repeat(s, '2') FROM t ORDER BY id").returns(&["abcabc", "xyzxyz"]),
        sql("SELECT lpad(s, '5', '*') FROM t ORDER BY id").returns(&["**abc", "**xyz"]),
        sql("SELECT rpad(s, '5', '*') FROM t ORDER BY id").returns(&["abc**", "xyz**"]),
        sql("SELECT array_length(ARRAY[7, 8], '1')").returns(&["2"]),
        sql("SELECT array_lower(ARRAY[7, 8], '1'), array_upper(ARRAY[7, 8], '1')")
            .returns(&["1|2"]),
        sql("SELECT array_length(ARRAY[7, 8], 'x')").fails("22P02"),
        sql("SELECT repeat(s, 'x') FROM t").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2592.
#[test]
fn should_accept_a_quoted_number_as_the_count_of_a_window_function() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, s TEXT)",
        "INSERT INTO t VALUES (1, 5, 'abc'), (2, 9, 'xyz')",
    ]);
    let script = [
        sql("SELECT id, lag(a, '1') OVER (ORDER BY id) FROM t ORDER BY id")
            .returns(&["1|NULL", "2|5"]),
        sql("SELECT id, lead(a, '1', '0') OVER (ORDER BY id) FROM t ORDER BY id")
            .returns(&["1|9", "2|0"]),
        sql("SELECT id, nth_value(a, '1') OVER (ORDER BY id) FROM t ORDER BY id")
            .returns(&["1|5", "2|5"]),
        sql("SELECT id, ntile('2') OVER (ORDER BY id) FROM t ORDER BY id").returns(&["1|1", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

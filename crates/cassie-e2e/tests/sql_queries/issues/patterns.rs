//! Open issues about patterns: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2521.
#[test]
fn should_accept_like_with_escape_on_a_catalog_name_column() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT nspname FROM pg_namespace WHERE nspname LIKE 'pub%' ESCAPE '/'")
            .returns(&["public"]),
        sql("SELECT nspname FROM pg_namespace WHERE nspname ILIKE 'PUB%' ESCAPE '/'")
            .returns(&["public"]),
        sql(
            "SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE $1::varchar || '%' ESCAPE \
             '/' ORDER BY nspname",
        )
        .bind(&["pg/_"])
        // Cassie keeps its graph types in the schema `cassie_graph`.
        .returns(&["cassie_graph", "information_schema", "public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2588.
#[test]
fn should_accept_qualified_pattern_operators() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT)",
        "INSERT INTO t VALUES (1, 'public'), (2, 'pg_x')",
    ]);
    let script = [
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~) '^pg_'").returns(&["2"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.!~) '^pg_'").returns(&["1"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~~) 'pub%'").returns(&["1"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.!~~) 'pub%'").returns(&["2"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~~*) 'PUB%'").returns(&["1"]),
        sql(
            "SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname OPERATOR(pg_catalog.~~) \
             'pub%'",
        )
        .returns(&["public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2289.
#[test]
fn should_return_the_position_of_a_match_with_regexp_instr() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT regexp_instr('abc', 'c')")
            .types(&[23])
            .returns(&["3"]),
        sql(
            "SELECT regexp_instr('abc', 'x'), regexp_instr('abcabc', 'b', 3), \
             regexp_instr('abcabc', 'b', 1, 2)",
        )
        .returns(&["0|5|5"]),
        sql(
            "SELECT regexp_instr('abcabc', 'b', 1, 2, 1), regexp_instr('ABC', 'c', 1, 1, \
             0, 'i')",
        )
        .returns(&["6|3"]),
        sql(
            "SELECT regexp_instr('foobarbaz', '(ba)(.)', 1, 1, 0, '', 2), \
             regexp_instr('foobarbaz', '(ba)(.)', 1, 2, 1, '', 1)",
        )
        .returns(&["6|9"]),
        sql("SELECT regexp_instr(NULL, 'a'), regexp_instr('a.b', '.', 1, 2, 0, 'q')")
            .returns(&["NULL|0"]),
        sql(
            "SELECT regexp_instr('abc', ''), regexp_instr('abc', 'b', 1, 1, 0, '', 2), \
             regexp_instr('abc', '(b)', 1, 1, 0, '', 0)",
        )
        .returns(&["1|0|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2289.
#[test]
fn should_refuse_invalid_arguments_of_regexp_instr() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT regexp_instr('abc', 'a', 0)").fails("22023"),
        sql("SELECT regexp_instr('abc', 'a', 1, 0)").fails("22023"),
        sql("SELECT regexp_instr('abc', 'a', 1, 1, 2)").fails("22023"),
        sql("SELECT regexp_instr('abc', 'a', 1, 1, 0, 'g')").fails("22023"),
        sql("SELECT regexp_instr('abc', 'a', 1, 1, 0, '', -1)").fails("22023"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2521.
#[test]
fn should_accept_like_with_escape_on_other_catalog_name_columns() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE lt2 (zzqcol INT)"]);
    let script = [
        sql("SELECT relname FROM pg_class WHERE relname LIKE 'lt2' ESCAPE '/'").returns(&["lt2"]),
        sql("SELECT relname FROM pg_class WHERE relname ILIKE 'LT2' ESCAPE '/'").returns(&["lt2"]),
        sql("SELECT attname FROM pg_attribute WHERE attname LIKE 'zzq%' ESCAPE '/'")
            .returns(&["zzqcol"]),
        sql("SELECT typname FROM pg_type WHERE typname LIKE 'int4' ESCAPE '/'").returns(&["int4"]),
        sql(
            "SELECT count(*) FROM pg_class WHERE relname = 'lt2' AND relname NOT LIKE \
             'lt%' ESCAPE '/'",
        )
        .returns(&["0"]),
        sql(
            "SELECT count(*) FROM pg_class WHERE relname = 'lt2' AND relname NOT ILIKE \
             'xx%' ESCAPE '/'",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2588.
#[test]
fn should_accept_the_case_insensitive_qualified_pattern_operators() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT)",
        "INSERT INTO t VALUES (1, 'public'), (2, 'pg_x')",
    ]);
    let script = [
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.!~~*) 'PUB%'").returns(&["2"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.~*) '^PG_'").returns(&["2"]),
        sql("SELECT id FROM t WHERE s OPERATOR(pg_catalog.!~*) '^PG_'").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

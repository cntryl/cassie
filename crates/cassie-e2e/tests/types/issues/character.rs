//! Open issues about character: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2172.
#[test]
fn should_pad_char_values() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE c (x CHAR(5))", "INSERT INTO c VALUES ('ab')"]);
    let script = [
        sql("SELECT '[' || x || ']', x, octet_length(x) FROM c").returns(&["[ab]|ab   |5"]),
        sql("INSERT INTO c VALUES ('é')").completes("INSERT 0 1"),
        sql("SELECT x, octet_length(x), length(x), x::text FROM c WHERE x = 'é'")
            .returns(&["é    |6|1|é"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2197.
#[test]
fn should_trim_spaces_of_a_value_in_a_varchar_array() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE va (a VARCHAR(3)[])"]);
    let script = [
        sql("INSERT INTO va VALUES (ARRAY['abc  '])").completes("INSERT 0 1"),
        sql("SELECT a FROM va").returns(&["{abc}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2246.
#[test]
fn should_drop_the_padding_of_a_cast_to_char_in_concatenation() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT 'x'::char(2) || 'y'").returns(&["xy"]),
        sql("SELECT a || '|' FROM (SELECT 'x'::char(2) AS a) q").returns(&["x|"]),
        sql("SELECT 'x '::text || 'y'::char(3)").returns(&["x y"]),
        sql("SELECT 'x'::char(2) || 'y'::char(2)").returns(&["xy"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2479.
#[test]
fn should_find_a_value_in_a_char_array() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ca (id INT, c CHAR(3), a CHAR(3)[])",
        "INSERT INTO ca VALUES (1, 'a', '{a,b}')",
    ]);
    let script = [
        sql("SELECT id FROM ca WHERE 'a' = ANY(a)").returns(&["1"]),
        sql("SELECT id FROM ca WHERE c = ANY(a)").returns(&["1"]),
        sql("SELECT id FROM ca WHERE 'a' <> ALL(a)").returns_nothing(),
        sql("SELECT array_position(a, 'b') FROM ca").returns(&["2"]),
        sql("SELECT array_position(a, c) FROM ca").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2610.
#[test]
fn should_drop_the_padding_of_a_char_value_stored_as_text() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, s TEXT, v VARCHAR(9))"]);
    let script = [
        sql("INSERT INTO t (id, s) SELECT 20, 'ab'::char(4)").completes("INSERT 0 1"),
        sql("INSERT INTO t (id, v) SELECT 21, 'ab'::char(4)").completes("INSERT 0 1"),
        sql("INSERT INTO t (id, s, v) VALUES (22, 'ab'::char(4), 'ab'::char(4))")
            .completes("INSERT 0 1"),
        sql("INSERT INTO t (id) VALUES (23)").completes("INSERT 0 1"),
        sql("UPDATE t SET s = 'ab'::char(4), v = 'ab'::char(4) WHERE id = 23")
            .completes("UPDATE 1"),
        sql("SELECT id, length(s), length(v), s = 'ab' FROM t ORDER BY id").returns(&[
            "20|2|NULL|t",
            "21|NULL|2|NULL",
            "22|2|2|t",
            "23|2|2|t",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2172.
#[test]
fn should_pad_only_the_char_value_in_an_array_constructor() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE c (x CHAR(5))", "INSERT INTO c VALUES ('ab')"]);
    let statement = sql("SELECT ARRAY['x', x] FROM c").returns(&[r#"{x,"ab   "}"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2197.
#[test]
fn should_refuse_other_characters_beyond_the_length_of_an_element() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE va (a VARCHAR(3)[])",
        "INSERT INTO va VALUES (ARRAY['x'])",
    ]);
    let script = [
        sql("INSERT INTO va VALUES (ARRAY['abcd'])").fails("22001"),
        sql("UPDATE va SET a = ARRAY['abcd']").fails("22001"),
        sql(r#"UPDATE va SET a = '{"de   "}'"#).completes("UPDATE 1"),
        sql("SELECT a FROM va").returns(&[r#"{"de "}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2479.
#[test]
fn should_compare_the_elements_of_a_char_array_in_every_condition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ca (id INT, c CHAR(3), a CHAR(3)[])",
        "INSERT INTO ca VALUES (1, 'a', '{a,b}'), (2, 'z', '{c,d}')",
    ]);
    let script = [
        sql("SELECT id FROM ca WHERE 'b' < ANY(a) ORDER BY id").returns(&["2"]),
        sql("SELECT id FROM ca WHERE c IN (SELECT unnest(a) FROM ca) ORDER BY id").returns(&["1"]),
        sql("SELECT x.id, y.id FROM ca x JOIN ca y ON x.c = ANY(y.a) ORDER BY 1, 2")
            .returns(&["1|1"]),
        sql(
            "SELECT array_positions(a, 'b'), array_remove(a, 'a'), array_replace(a, 'b', 'e') \
             FROM ca WHERE id = 1",
        )
        .returns(&[r#"{2}|{"b  "}|{"a  ",e}"#]),
        sql("SELECT id FROM ca WHERE $1 <> ALL(a)")
            .bind(&["a"])
            .returns(&["2"]),
        sql("SELECT id FROM ca WHERE c = ANY($1)")
            .bind(&["{a,q}"])
            .returns(&["1"]),
        sql("UPDATE ca SET id = id WHERE 'a' <> ALL(a) RETURNING id").returns(&["2"]),
        sql("DELETE FROM ca WHERE 'a' <> ALL(a) RETURNING id").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2479.
#[test]
fn should_compare_a_char_array_as_a_whole_without_trailing_blanks() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (n INT, c3 CHAR(3), ca CHAR(3)[])",
        "INSERT INTO k VALUES (1, 'a', '{a,b}'), (2, 'b', '{b,c}')",
    ]);
    let script = [
        sql("SELECT n FROM k WHERE ca @> '{a}'").returns(&["1"]),
        sql(r#"SELECT CASE ca WHEN '{"a  ","b  "}' THEN 'y' ELSE 'n' END FROM k ORDER BY n"#)
            .returns(&["y", "n"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2610.
#[test]
fn should_drop_the_padding_when_merge_or_upsert_stores_a_char_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT, v VARCHAR(9))",
        "INSERT INTO t (id) VALUES (2), (3)",
    ]);
    let script =
        [
            sql(
                "MERGE INTO t USING (VALUES (1)) x(i) ON t.id = x.i WHEN NOT MATCHED THEN INSERT \
             (id, s, v) VALUES (x.i, 'ab'::char(4), 'ab'::char(4))",
            )
            .completes("MERGE 1"),
            sql(
                "MERGE INTO t USING (VALUES (2)) x(i) ON t.id = x.i WHEN MATCHED THEN UPDATE SET \
             s = 'ab'::char(4), v = 'ab'::char(4)",
            )
            .completes("MERGE 1"),
            sql(
                "INSERT INTO t (id) VALUES (3) ON CONFLICT (id) DO UPDATE SET s = 'ab'::char(4), \
             v = 'ab'::char(4)",
            )
            .completes("INSERT 0 1"),
            sql("SELECT id, length(s), length(v), s = 'ab', v = 'ab' FROM t ORDER BY id")
                .returns(&["1|2|2|t|t", "2|2|2|t|t", "3|2|2|t|t"]),
        ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2610.
#[test]
fn should_drop_the_padding_when_create_table_as_stores_text() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE g AS SELECT 'ab'::char(4)::text AS s, 'ab'::char(4)::varchar(9) AS v")
            .completes("SELECT 1"),
        sql("SELECT length(s), length(v), s = 'ab' FROM g").returns(&["2|2|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2776.
#[test]
fn should_store_text_of_any_length_in_a_bpchar_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE bp (id INT PRIMARY KEY, a BPCHAR, b BPCHAR[], c CHARACTER)",
        "CREATE INDEX bp_a ON bp (a)",
    ]);
    let script = [
        sql("INSERT INTO bp VALUES (1, 'abc', '{abcd,e}', 'x'), (2, 'de  ', NULL, NULL)")
            .succeeds(),
        sql("UPDATE bp SET a = a || 'def' WHERE id = 1").succeeds(),
        sql("SELECT a || '', length(a), b, c FROM bp ORDER BY id")
            .returns(&["abcdef|6|{abcd,e}|x", "de|2|NULL|NULL"]),
        sql("SELECT id FROM bp WHERE a = 'de'").returns(&["2"]),
        sql("SELECT id FROM bp WHERE a = 'abcdef   '").returns(&["1"]),
        sql("INSERT INTO bp (id, c) VALUES (3, 'xy')").fails("22001"),
        sql("INSERT INTO bp (id, a) VALUES (4, 'de')").succeeds(),
        sql("SELECT count(*), count(DISTINCT a) FROM bp").returns(&["3|2"]),
        sql("CREATE UNIQUE INDEX bp_u ON bp (a)").fails("23505"),
        sql(
            "SELECT character_maximum_length FROM information_schema.columns \
             WHERE table_name = 'bp' AND column_name IN ('a', 'c') ORDER BY column_name",
        )
        .returns(&["NULL", "1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

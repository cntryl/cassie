//! Open issues about functions: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2168.
#[test]
fn should_match_mixed_greedy_with_lazy_patterns() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("SELECT regexp_replace('<a><b>', '<.*?>', 'X')")
        .returns(&["X<b>"])
        .or_fails("0A000");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2318.
#[test]
fn should_find_a_built_in_function_with_its_schema() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE a (s TEXT)", "INSERT INTO a VALUES ('x')"]);
    let statement = sql("SELECT pg_catalog.upper(s) FROM a").returns(&["X"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2372.
#[test]
fn should_accept_nullif_for_more_types() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, d DATE, j JSONB, u UUID, c TIME, s TIMESTAMP)",
        "INSERT INTO t VALUES (1, '2026-01-01', '{\"a\":1}', \
         '00000000-0000-0000-0000-000000000001', '10:00', '2026-01-01 10:00')",
    ]);
    let script = [
        sql("SELECT nullif('2026-01-01'::timestamptz, '2026-01-01'::timestamptz)")
            .returns(&["NULL"]),
        sql("SELECT nullif('1 day'::interval, '1 day'::interval)").returns(&["NULL"]),
        sql("SELECT nullif(d, d), nullif(u, u), nullif(c, c), nullif(s, s) FROM t")
            .returns(&["NULL|NULL|NULL|NULL"]),
        sql("SELECT nullif(d, '2026-01-02'::date) FROM t").returns(&["2026-01-01"]),
        sql("UPDATE t SET j = nullif(j, '{}') RETURNING j").returns(&[r#"{"a": 1}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2372.
#[test]
fn should_cast_temporal_conditionals_in_the_statement_time_zone() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SET TIME ZONE 'America/New_York'").completes("SET"),
        sql("SELECT greatest(TIMESTAMP '2024-01-01 12:00', \
             TIMESTAMPTZ '2024-01-01 17:00+00')")
        .returns(&["2024-01-01 12:00:00-05"]),
        sql("SELECT nullif(TIMESTAMP '2024-01-01 12:00', \
             TIMESTAMPTZ '2024-01-01 17:00+00') IS NULL")
        .returns(&["t"]),
        sql("SET TIME ZONE 'UTC'").completes("SET"),
        sql("SELECT least(TIMESTAMP '2024-01-01 12:00', \
             TIMESTAMPTZ '2024-01-01 11:00+00')")
        .returns(&["2024-01-01 11:00:00+00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2372.
#[test]
fn should_compare_arrays_in_greatest_least_nullif() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT greatest(ARRAY[1,3], ARRAY[2])").returns(&["{2}"]),
        sql("SELECT least(ARRAY[1,3], ARRAY[2])").returns(&["{1,3}"]),
        sql("SELECT nullif(ARRAY[1,2], ARRAY[1,2])").returns(&["NULL"]),
        sql("SELECT greatest(ARRAY[1::int], ARRAY[2::numeric])").returns(&["{2}"]),
        sql("SELECT nullif(ARRAY[1::numeric], ARRAY[1::bigint])").returns(&["NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2385.
#[test]
fn should_evaluate_a_volatile_condition_once_per_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE h (id INT)",
        "INSERT INTO h VALUES (1), (2), (3), (4)",
        "CREATE SEQUENCE s1",
    ]);
    let script = [
        sql(
            "SELECT id FROM h WHERE EXISTS (SELECT 1 FROM h k WHERE k.id = h.id) AND \
             nextval('s1') <= 4",
        )
        .returns(&["1", "2", "3", "4"]),
        sql("SELECT nextval('s1')").returns(&["5"]),
        sql(
            "SELECT id FROM h WHERE (SELECT k.id FROM h k WHERE k.id = h.id) = id AND \
             nextval('s1') <= 9",
        )
        .returns(&["1", "2", "3", "4"]),
        sql("SELECT currval('s1')").returns(&["9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2569.
#[test]
fn should_follow_the_template_in_to_number() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_number('<12>', '99PR')").returns(&["-12"]),
        sql("SELECT to_number('123456', '99999V99')").returns(&["1234.560000000000000000"]),
        sql("SELECT to_number('12.4', '99V9')").returns(&["1.20000000000000000"]),
        sql("SELECT to_number('123,000', '999G')").returns(&["123"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2398.
#[test]
fn should_refuse_arguments_that_no_overload_takes() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [sql("SELECT upper('a'), upper('a'::varchar), upper(NULL)").returns(&["A|A|NULL"]), sql("SELECT upper(5)").fails("42883"), sql("SELECT length(5)").fails("42883"), sql("SELECT age('2024-01-10'::text)").fails("42883"), sql("SELECT make_date('2024'::text, 1, 1)").fails("42883"), sql("SELECT make_date('2024', 1, 1)").returns(&["2024-01-01"]), sql("SELECT date_bin('1 day', '2024-01-10'::text, now())").fails("42883"), sql("SELECT justify_days('1 day'::text)").fails("42883"), sql("SELECT to_char('invalid'::timetz, 'HH24')").fails("22007"), sql("SELECT to_char('10:00'::timetz, 'HH24')").fails("42883"), sql(r#"SELECT json_extract_path('{"a":{"b":1}}'::json, 'a', 'b'), split_part('a,b', ',', 2::smallint)"#).returns(&["1|b"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2168.
#[test]
fn should_match_lazy_patterns_in_every_pattern_function() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT regexp_replace('<a><b>', '<.*?>', 'X', 'g')")
            .returns(&["XX"])
            .or_fails("0A000"),
        sql("SELECT regexp_count('<a><b>', '<.*?>')")
            .returns(&["2"])
            .or_fails("0A000"),
        sql("SELECT regexp_split_to_array('<a><b>x', '<.*?>')")
            .returns(&[r#"{"","",x}"#])
            .or_fails("0A000"),
        sql("SELECT regexp_match('<a><b>', '<.*?>')")
            .returns(&["{<a>}"])
            .or_fails("0A000"),
        sql("SELECT regexp_substr('<a><b>', '<.*?>')")
            .returns(&["<a>"])
            .or_fails("0A000"),
        sql("SELECT substring('<a><b>' FROM '<.*?>')")
            .returns(&["<a>"])
            .or_fails("0A000"),
        sql("SELECT regexp_replace('abbbc', 'a.*?b+', 'X')")
            .returns(&["Xbbc"])
            .or_fails("0A000"),
        sql("SELECT regexp_count('abbbabbb', 'a.*?b+')")
            .returns(&["2"])
            .or_fails("0A000"),
        sql("SELECT regexp_split_to_array('xabbby', 'a.*?b+')")
            .returns(&["{x,bby}"])
            .or_fails("0A000"),
        sql("SELECT regexp_substr('abbbc', 'a.*?b+')")
            .returns(&["ab"])
            .or_fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2318.
#[test]
fn should_find_built_in_aggregates_as_well_as_views_with_their_schema() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (s TEXT)",
        "INSERT INTO a VALUES ('x'), ('y')",
    ]);
    let script = [
        sql("SELECT pg_catalog.count(*), pg_catalog.max(s), pg_catalog.string_agg(s, ',' ORDER BY s) FROM a").returns(&["2|y|x,y"]),
        sql("CREATE VIEW va AS SELECT pg_catalog.upper(s) AS u FROM a").completes("CREATE VIEW"),
        sql("SELECT u FROM va ORDER BY 1").returns(&["X", "Y"]),
        sql("SELECT pg_catalog.length(s), pg_catalog.abs(-1) FROM a WHERE s = 'x'").returns(&["1|1"]),
        sql("SELECT * FROM pg_catalog.generate_series(1, 2)").returns(&["1", "2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2385.
#[test]
fn should_evaluate_a_volatile_condition_beside_in_once_per_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE h (id INT)",
        "INSERT INTO h VALUES (1), (2), (3), (4)",
        "CREATE SEQUENCE s2",
    ]);
    let script = [
        sql("SELECT id FROM h WHERE id IN (SELECT id FROM h) AND nextval('s2') <= 4")
            .returns(&["1", "2", "3", "4"]),
        sql("SELECT nextval('s2')").returns(&["5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2569.
#[test]
fn should_refuse_a_to_number_template_that_is_not_supported() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_number('12', '99')").returns(&["12"]),
        sql("SELECT to_number('1.2e3', '9.9EEEE')").fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2643.
#[test]
fn should_name_every_argument_type_of_a_function_call_that_no_signature_takes() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT set_config('application_name', 'n', 1)")
            .fails("42883")
            .with_error_field(
                'M',
                "function set_config(unknown, unknown, integer) does not exist",
            ),
        sql("SELECT string_to_array('a', 1)")
            .fails("42883")
            .with_error_field(
                'M',
                "function string_to_array(unknown, integer) does not exist",
            ),
        sql("SELECT array_to_string(ARRAY[1], 5)")
            .fails("42883")
            .with_error_field(
                'M',
                "function array_to_string(integer[], integer) does not exist",
            ),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

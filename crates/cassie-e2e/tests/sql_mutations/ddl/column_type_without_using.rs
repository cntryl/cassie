//! `ALTER COLUMN ... TYPE` without `USING`, and the assignment cast of a
//! `USING` result (#2114). Expected values and codes are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// A table of one column `c` with the value `literal` and a NULL.
fn table(declared: &str, literal: &str) -> SqlFixture {
    sql_fixture(
        "type-without-using",
        &[
            &format!("CREATE TABLE converted (id INT PRIMARY KEY, c {declared})"),
            &format!("INSERT INTO converted VALUES (1, {literal}), (2, NULL)"),
        ],
    )
}

fn observed(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT c::text, pg_typeof(c)::text FROM converted ORDER BY id")
}

fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    match fixture.execute(sql) {
        Ok(_) => "accepted",
        Err(error) => error.sql_state(),
    }
}

#[test]
fn should_change_a_column_type_without_using_in_every_spelling() {
    // Arrange
    let spellings = [
        "ALTER COLUMN n TYPE BIGINT",
        "ALTER COLUMN n SET DATA TYPE BIGINT",
        "ALTER n TYPE BIGINT",
    ];
    for spelling in spellings {
        let fixture = sql_fixture(
            "type-spelling",
            &[
                "CREATE TABLE spelled (id INT PRIMARY KEY, n INT DEFAULT 7)",
                "CREATE INDEX spelled_n ON spelled (n)",
                "INSERT INTO spelled VALUES (1, 10)",
            ],
        );

        // Act
        let altered = state(&fixture, &format!("ALTER TABLE spelled {spelling}"));

        // Assert
        assert_eq!(altered, "accepted", "{spelling}");
        fixture
            .execute("INSERT INTO spelled (id) VALUES (2)")
            .expect("insert the default");
        assert_eq!(
            fixture.rows("SELECT id, n::text, pg_typeof(n)::text FROM spelled ORDER BY id"),
            vec![
                vec![Value::Int64(1), text("10"), text("bigint")],
                vec![Value::Int64(2), text("7"), text("bigint")],
            ],
            "{spelling}"
        );
        assert_eq!(
            fixture.rows("SELECT id FROM spelled WHERE n = 10"),
            vec![vec![Value::Int64(1)]],
            "{spelling}"
        );
    }
}

#[test]
fn should_convert_every_value_with_the_assignment_cast() {
    // Arrange
    let cases = [
        ("INT", "22", "TEXT", "22", "text"),
        ("INT", "22", "NUMERIC(20,2)", "22.00", "numeric"),
        ("NUMERIC(20,2)", "22.50", "INT", "23", "integer"),
        ("DOUBLE PRECISION", "22.5", "INT", "22", "integer"),
        ("BOOLEAN", "true", "TEXT", "true", "text"),
        (
            "DATE",
            "'2024-01-02'",
            "TIMESTAMP",
            "2024-01-02 00:00:00",
            "timestamp without time zone",
        ),
        (
            "TIMESTAMP",
            "'2024-01-02 03:04:05'",
            "DATE",
            "2024-01-02",
            "date",
        ),
        (
            "TIMESTAMP",
            "'2024-01-02 03:04:05'",
            "TIME",
            "03:04:05",
            "time without time zone",
        ),
        ("JSON", "'{\"a\":1}'", "JSONB", "{\"a\": 1}", "jsonb"),
        ("INT[]", "ARRAY[1,2]", "TEXT[]", "{1,2}", "text[]"),
        ("VARCHAR(10)", "'abc'", "TEXT", "abc", "text"),
        ("TEXT", "'ab  '", "VARCHAR(2)", "ab", "character varying"),
    ];
    for (from, literal, to, value, type_name) in cases {
        let fixture = table(from, literal);

        // Act
        let altered = state(
            &fixture,
            &format!("ALTER TABLE converted ALTER COLUMN c TYPE {to}"),
        );

        // Assert
        assert_eq!(altered, "accepted", "{from} -> {to}");
        assert_eq!(
            observed(&fixture),
            vec![
                vec![text(value), text(type_name)],
                vec![Value::Null, text(type_name)],
            ],
            "{from} -> {to}"
        );
    }
}

#[test]
fn should_convert_the_using_result_with_the_assignment_cast() {
    // Arrange
    let cases = [
        ("INT", "22", "TEXT", "c", "22", Value::Null, "text"),
        ("INT", "22", "TEXT", "c + 1", "23", Value::Null, "text"),
        ("INT", "22", "BIGINT", "'8'", "8", text("8"), "bigint"),
        (
            "INT",
            "22",
            "NUMERIC(20,2)",
            "c * 2",
            "44.00",
            Value::Null,
            "numeric",
        ),
        (
            "TEXT",
            "'abc'",
            "VARCHAR(5)",
            "c",
            "abc",
            Value::Null,
            "character varying",
        ),
    ];
    for (from, literal, to, using, first, second, type_name) in cases {
        let fixture = table(from, literal);

        // Act
        let altered = state(
            &fixture,
            &format!("ALTER TABLE converted ALTER COLUMN c TYPE {to} USING {using}"),
        );

        // Assert
        assert_eq!(altered, "accepted", "{from} -> {to} USING {using}");
        assert_eq!(
            observed(&fixture),
            vec![
                vec![text(first), text(type_name)],
                vec![second, text(type_name)],
            ],
            "{from} -> {to} USING {using}"
        );
    }
}

#[test]
fn should_refuse_a_type_without_an_assignment_cast() {
    // Arrange
    let cases = [
        ("TEXT", "'22'", "INT"),
        ("INT", "22", "BOOLEAN"),
        ("BOOLEAN", "true", "INT"),
        ("TEXT", "'{}'", "JSONB"),
        ("INT", "22", "DATE"),
        ("TEXT[]", "ARRAY['1']", "INT[]"),
    ];
    for (from, literal, to) in cases {
        let fixture = table(from, literal);
        let before = observed(&fixture);
        let statements = [
            format!("ALTER TABLE converted ALTER COLUMN c TYPE {to}"),
            format!("ALTER TABLE converted ALTER COLUMN c TYPE {to} USING c"),
        ];

        // Act
        let states = statements.map(|sql| state(&fixture, &sql));

        // Assert
        assert_eq!(states, ["42804", "42804"], "{from} -> {to}");
        assert_eq!(observed(&fixture), before, "{from} -> {to}");
    }
}

#[test]
fn should_refuse_a_type_without_an_assignment_cast_on_an_empty_table() {
    // Arrange
    let fixture = sql_fixture(
        "type-without-using-empty",
        &["CREATE TABLE empty (id INT, c TEXT)"],
    );

    // Act
    let refused = state(&fixture, "ALTER TABLE empty ALTER COLUMN c TYPE INT");

    // Assert
    assert_eq!(refused, "42804");
}

#[test]
fn should_report_a_value_that_does_not_fit_the_new_length() {
    // Arrange
    let fixture = table("TEXT", "'abc'");
    let before = observed(&fixture);

    // Act
    let refused = state(
        &fixture,
        "ALTER TABLE converted ALTER COLUMN c TYPE VARCHAR(2)",
    );

    // Assert
    assert_eq!(refused, "22001");
    assert_eq!(observed(&fixture), before);
}

#[test]
fn should_refuse_a_value_that_does_not_fit_a_length_of_the_new_type() {
    // Arrange
    let cases = [
        ("TEXT[]", "'{abcdef}'", "VARCHAR(3)[]", "22001"),
        ("TEXT[]", "'{abcdef}'", "CHAR(3)[]", "22001"),
        ("VARCHAR(10)[]", "'{abcdef}'", "VARCHAR(3)[]", "22001"),
        ("BIT(4)", "'1010'", "BIT(3)", "22026"),
        ("BIT(4)", "'1010'", "BIT(6)", "22026"),
        ("BIT(4)", "'1010'", "VARBIT(3)", "22001"),
        ("VARBIT", "'10101'", "BIT(4)", "22026"),
        ("BIT(4)[]", "'{1010}'", "BIT(3)[]", "22026"),
        ("BIT(4)[]", "'{1010}'", "VARBIT(3)[]", "22001"),
        ("NUMERIC[]", "'{12345.6}'", "NUMERIC(3,1)[]", "22003"),
    ];
    for (declared, literal, target, code) in cases {
        for using in ["", " USING c"] {
            let fixture = table(declared, literal);
            let before = observed(&fixture);

            // Act
            let altered = state(
                &fixture,
                &format!("ALTER TABLE converted ALTER COLUMN c TYPE {target}{using}"),
            );

            // Assert
            assert_eq!(altered, code, "{declared} to {target}{using}");
            assert_eq!(observed(&fixture), before, "{declared} to {target}{using}");
        }
    }
}

#[test]
fn should_keep_values_whose_excess_an_assignment_drops() {
    // Arrange
    let cases = [
        ("TEXT[]", "'{\"ab  \"}'", "VARCHAR(3)[]", "{\"ab \"}"),
        ("TEXT[]", "'{ab}'", "CHAR(3)[]", "{\"ab \"}"),
        ("NUMERIC[]", "'{12.345}'", "NUMERIC(10,2)[]", "{12.35}"),
        ("BIT(4)", "'1010'", "VARBIT(6)", "1010"),
    ];
    for (declared, literal, target, expected) in cases {
        let fixture = table(declared, literal);

        // Act
        let altered = state(
            &fixture,
            &format!("ALTER TABLE converted ALTER COLUMN c TYPE {target}"),
        );

        // Assert
        assert_eq!(altered, "accepted", "{declared} to {target}");
        assert_eq!(
            fixture.rows("SELECT c::text FROM converted WHERE id = 1"),
            vec![vec![text(expected)]],
            "{declared} to {target}"
        );
    }
}

#[test]
fn should_refuse_a_default_that_does_not_fit_the_new_length() {
    // Arrange
    let fixture = sql_fixture(
        "type-default-length",
        &["CREATE TABLE bits (id INT PRIMARY KEY, c BIT(4) DEFAULT '1010')"],
    );

    // Act
    let altered = state(&fixture, "ALTER TABLE bits ALTER COLUMN c TYPE BIT(3)");

    // Assert
    assert_eq!(altered, "22026");
    fixture
        .execute("INSERT INTO bits (id) VALUES (1)")
        .expect("insert the default");
    assert_eq!(
        fixture.rows("SELECT c::text FROM bits"),
        vec![vec![text("1010")]]
    );
}

#[test]
fn should_convert_a_timestamp_array_in_the_time_zone_of_the_session() {
    // Arrange
    for using in ["", " USING a", " USING a::timestamptz[]"] {
        let fixture = sql_fixture(
            "timestamp-array-zone",
            &[
                "SET TIME ZONE 'Europe/Berlin'",
                "CREATE TABLE zoned (id INT PRIMARY KEY, \
                 a TIMESTAMP[] DEFAULT '{\"2024-07-02 03:04:05\"}')",
                "INSERT INTO zoned VALUES (1, '{\"2024-07-02 03:04:05\"}')",
            ],
        );

        // Act
        let altered = state(
            &fixture,
            &format!("ALTER TABLE zoned ALTER COLUMN a TYPE TIMESTAMPTZ[]{using}"),
        );

        // Assert
        assert_eq!(altered, "accepted", "{using}");
        fixture
            .execute("INSERT INTO zoned (id) VALUES (2)")
            .expect("insert the default");
        assert_eq!(
            fixture.rows("SELECT a::text FROM zoned ORDER BY id"),
            vec![vec![text("{\"2024-07-02 03:04:05+02\"}")]; 2],
            "{using}"
        );
    }
}

#[test]
fn should_write_a_timestamp_array_as_text_without_a_zone() {
    // Arrange
    let fixture = table("TIMESTAMP(3)[]", "'{\"2024-07-02 03:04:05.123\"}'");

    // Act
    let altered = state(&fixture, "ALTER TABLE converted ALTER COLUMN c TYPE TEXT[]");

    // Assert
    assert_eq!(altered, "accepted");
    assert_eq!(
        fixture.rows("SELECT c::text FROM converted WHERE id = 1"),
        vec![vec![text("{\"2024-07-02 03:04:05.123\"}")]]
    );
}

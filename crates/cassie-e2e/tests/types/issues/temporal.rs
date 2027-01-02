//! Open issues about temporal: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2167.
#[test]
fn should_compare_timestamp_with_timestamptz_in_joins() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE a (id INT PRIMARY KEY, t TIMESTAMP, z TIMESTAMPTZ)",
        "CREATE TABLE b (id INT PRIMARY KEY, t TIMESTAMP, z TIMESTAMPTZ)",
        "INSERT INTO a VALUES (1, '2026-01-02 03:04:05', '2026-01-02 03:04:05+00')",
        "INSERT INTO b VALUES (1, '2026-01-02 03:04:05', '2026-01-02 03:04:05+00')",
    ]);
    let script = [
        sql("SELECT a.id, b.id FROM a JOIN b ON a.t = b.z").returns(&["1|1"]),
        sql("SELECT count(*) FROM (SELECT z FROM a UNION SELECT t FROM b) q").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2170.
#[test]
fn should_accept_the_remaining_clock_defaults() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE d1 (x INT, y DATE DEFAULT CURRENT_TIMESTAMP)").completes("CREATE TABLE"),
        sql("CREATE TABLE d2 (x INT, y TIME DEFAULT LOCALTIME)").completes("CREATE TABLE"),
        sql("CREATE TABLE d3 (x INT, y TIMETZ DEFAULT CURRENT_TIME)").completes("CREATE TABLE"),
        sql("INSERT INTO d1 (x) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT count(y) FROM d1").returns(&["1"]),
        sql("SET TIME ZONE 'Europe/Berlin'").completes("SET"),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO d2 (x) VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO d3 (x) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT d2.y = LOCALTIME, d3.y = CURRENT_TIME FROM d2, d3").returns(&["t|t"]),
        sql("COMMIT").completes("COMMIT"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2170.
#[test]
fn should_compare_rows_that_hold_a_timestamp() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (t TIMESTAMP)",
        "INSERT INTO a VALUES ('2026-01-02 03:04:05')",
    ]);
    let script = [
        sql("SELECT (t, 1) = (t, 1) FROM a").returns(&["t"]),
        sql("SET TIME ZONE 'Europe/Berlin'").completes("SET"),
        sql("SELECT (t, 1) = (TIMESTAMPTZ '2026-01-02 02:04:05+00', 1) FROM a").returns(&["t"]),
        sql("SELECT (t, 1) < (TIMESTAMP '2026-01-02 03:04:05.000001', 0) FROM a").returns(&["t"]),
        sql("SELECT (t, 1) = (NULL::timestamp, 1) FROM a").returns(&["NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2184.
#[test]
fn should_refuse_year_zero_in_a_date() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE y (d DATE)"]);
    let statement = sql("INSERT INTO y VALUES ('0000-01-01')").fails("22008");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2189.
#[test]
fn should_read_timestamps_from_arrays_in_the_session_time_zone() {
    // Arrange
    let mut database = Database::with(&["SET TIME ZONE 'Europe/Berlin'"]);
    let script = [
        sql("SELECT (ARRAY[TIMESTAMP '2026-01-01 12:00:00'])[1]::timestamptz")
            .returns(&["2026-01-01 12:00:00+01"]),
        sql("SELECT u::timestamptz FROM unnest(ARRAY[TIMESTAMP '2026-01-01 12:00:00']) u")
            .returns(&["2026-01-01 12:00:00+01"]),
        sql("SELECT ARRAY[TIMESTAMP '2026-01-01 12:00:00']::timestamptz[]")
            .returns(&[r#"{"2026-01-01 12:00:00+01"}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2208.
#[test]
fn should_accept_infinity_or_distant_years_in_time_bucket() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT time_bucket('1 day', TIMESTAMP '10000-01-02 12:00:00')")
            .returns(&["10000-01-02 00:00:00"]),
        sql("SELECT time_bucket('1 day', TIMESTAMP 'infinity')").returns(&["infinity"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2316.
#[test]
fn should_return_the_types_of_postgresql_from_date_arithmetic() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (n NUMERIC(6,2), r REAL, d DATE, t TIME, ts TIMESTAMP)",
        "INSERT INTO a VALUES (-1.50, -2.5, '2026-01-02', '10:00', '2026-01-01 12:00')",
    ]);
    let script = [
        sql("SELECT pg_typeof(abs(n)), pg_typeof(abs(r)), pg_typeof(d - ts) FROM a")
            .returns(&["numeric|real|interval"]),
        sql("SELECT abs(n) AS n, abs(r) AS r FROM a")
            .names(&["n", "r"])
            .types(&[1700, 700])
            .returns(&["1.50|2.5"]),
        sql("SELECT pg_typeof(t * 2.0::float8), pg_typeof(-(t + interval '1 hour')) FROM a")
            .returns(&["interval|interval"]),
        sql("SELECT d - ts FROM a").returns(&["12:00:00"]),
        sql("SELECT t * 2.0::float8 FROM a").returns(&["20:00:00"]),
        sql("SELECT -(t + interval '1 hour') FROM a").returns(&["-11:00:00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2345.
#[test]
fn should_join_both_timestamp_types_of_derived_tables_with_using() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE a (t TIMESTAMP)",
        "CREATE TABLE b (z TIMESTAMPTZ)",
        "INSERT INTO a VALUES ('2026-01-02 03:04:05')",
        "INSERT INTO b VALUES ('2026-01-02 03:04:05+00')",
    ]);
    let statement = sql(
        "SELECT count(*) FROM (SELECT t AS k FROM a) x JOIN (SELECT z AS k FROM b) y USING (k)",
    )
    .returns(&["1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2396.
#[test]
fn should_compare_a_time_with_an_interval() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tm (id INT, t TIME)",
        "INSERT INTO tm VALUES (1, '09:30'), (2, '12:00')",
    ]);
    let script = [
        sql("SELECT id FROM tm WHERE t > INTERVAL '10 hours'").returns(&["2"]),
        sql("SELECT '10:00'::time = INTERVAL '10 hours'").returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2429.
#[test]
fn should_join_both_timestamp_types_with_using() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE k1 (k TIMESTAMP, a INT)",
        "CREATE TABLE k2 (k TIMESTAMPTZ, b INT)",
        "INSERT INTO k1 VALUES ('2026-01-02 00:00', 1)",
        "INSERT INTO k2 VALUES ('2026-01-02 00:00', 2)",
    ]);
    let script = [
        sql("SELECT a, b FROM k1 JOIN k2 USING (k)").returns(&["1|2"]),
        sql("SELECT pg_typeof(k) FROM k1 JOIN k2 USING (k)").returns(&["timestamp with time zone"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2566.
#[test]
fn should_read_weeks_or_centuries_in_to_date() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_date('2024 10', 'YYYY WW')").returns(&["2024-03-04"]),
        sql("SELECT to_date('2024 3 2', 'YYYY MM W')").returns(&["2024-03-08"]),
        sql("SELECT to_timestamp('2024061', 'IYYYIDDD')").returns(&["2024-03-01 00:00:00+00"]),
        sql("SELECT to_date('21', 'CC')").returns(&["2001-01-01"]),
        sql("SELECT to_date('19 97', 'CC YY')").returns(&["1897-01-01"]),
        sql("SELECT to_timestamp('2024 1st 3', 'YYYY FMMMth DD')")
            .returns(&["2024-01-03 00:00:00+00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2566.
#[test]
fn should_complete_a_short_year_in_to_date() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_date('024', 'YYY'), to_date('4', 'Y')").returns(&["2024-01-01|2004-01-01"]),
        sql("SELECT to_date('7/2/16', 'Y/MM/DD')").returns(&["2007-02-16"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2566.
#[test]
fn should_refuse_a_day_of_the_year_that_does_not_exist() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("SELECT to_date('2023-366', 'YYYY-DDD')").fails("22008");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2589.
#[test]
fn should_subtract_dates_from_timestamps_of_another_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, created TIMESTAMP, ctz TIMESTAMPTZ, d DATE)",
        "INSERT INTO e VALUES (1, '2024-01-01 10:00', '2024-01-01 12:00+00', '2024-01-01')",
    ]);
    let script = [
        sql("SELECT ctz - created FROM e").returns(&["02:00:00"]),
        sql("SELECT created - ctz FROM e").returns(&["-02:00:00"]),
        sql("SELECT ctz - d FROM e").returns(&["12:00:00"]),
        sql("SELECT created - d FROM e").returns(&["10:00:00"]),
        sql("SELECT id FROM e WHERE now() - created > interval '1 day'").returns(&["1"]),
        sql("DELETE FROM e WHERE now() - created > interval '1 day'").completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2589.
#[test]
fn should_subtract_a_timestamp_in_the_time_zone_of_the_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, created TIMESTAMP, ctz TIMESTAMPTZ)",
        "INSERT INTO e VALUES (1, '2024-01-01 10:00', '2024-01-01 12:00+00')",
    ]);
    let script = [
        sql("SET TIME ZONE 'Asia/Kolkata'").completes("SET"),
        sql("SELECT ctz - created FROM e").returns(&["07:30:00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2608.
#[test]
fn should_accept_a_time_zone_written_as_an_offset() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT '2024-01-01 00:00'::timestamp AT TIME ZONE '+03:00'")
            .returns(&["2024-01-01 03:00:00+00"]),
        sql("SELECT '2024-01-01 00:00'::timestamp AT TIME ZONE '+03'")
            .returns(&["2024-01-01 03:00:00+00"]),
        sql("SELECT timezone('+03', '2024-01-01 00:00'::timestamp)")
            .returns(&["2024-01-01 03:00:00+00"]),
        sql("SELECT '2024-01-01 00:00+00'::timestamptz AT TIME ZONE '-05:30'")
            .returns(&["2024-01-01 05:30:00"]),
        sql("SET TIME ZONE '+03:00'").completes("SET"),
        sql("SELECT '2024-01-01 00:00+00'::timestamptz").returns(&["2023-12-31 21:00:00-03"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2963.
#[test]
fn should_keep_infinity_when_a_timestamp_is_subtracted_outside_utc() {
    // Arrange
    let mut database = Database::with(&[]);
    let instant = "'2026-01-01 00:00:00+00'::timestamptz";
    let mut script = Vec::new();
    for (zone, finite) in [
        ("Asia/Tokyo", "03:00:00|-03:00:00"),
        ("America/New_York", "17:00:00|-17:00:00"),
        ("UTC", "12:00:00|-12:00:00"),
    ] {
        script.extend([
            sql(&format!("SET TIME ZONE '{zone}'")).completes("SET"),
            sql(&format!(
                "SELECT 'infinity'::timestamp - {instant}, '-infinity'::timestamp - {instant}, \
                 'infinity'::date - {instant}, '-infinity'::date - {instant}"
            ))
            .returns(&["infinity|-infinity|infinity|-infinity"]),
            sql(&format!(
                "SELECT {instant} - 'infinity'::timestamp, {instant} - '-infinity'::timestamp, \
                 {instant} - 'infinity'::date, {instant} - '-infinity'::date"
            ))
            .returns(&["-infinity|infinity|-infinity|infinity"]),
            sql("SELECT 'infinity'::timestamp - 'infinity'::timestamptz").fails("22008"),
            sql(&format!(
                "SELECT '2026-01-01 12:00:00'::timestamp - {instant}, \
                 {instant} - '2026-01-01 12:00:00'::timestamp"
            ))
            .returns(&[finite]),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

//! Further open issues about temporal values: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2170.
#[test]
fn should_take_the_date_of_a_clock_default_from_the_session_time_zone() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE d (x INT, y DATE DEFAULT CURRENT_TIMESTAMP)"]);
    // The two zones are 26 hours apart, so they never share a date.
    let script = [
        sql("SET TIME ZONE 'Etc/GMT-14'").completes("SET"),
        sql("INSERT INTO d (x) VALUES (1)").completes("INSERT 0 1"),
        sql("SET TIME ZONE 'Etc/GMT+12'").completes("SET"),
        sql("INSERT INTO d (x) VALUES (2)").completes("INSERT 0 1"),
        sql("SELECT count(DISTINCT y) FROM d").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2184.
#[test]
fn should_refuse_year_zero_in_every_text_input_of_a_date() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE y (d DATE)"]);
    let script = [
        sql("SELECT '0000-01-01'::date").fails("22008"),
        sql("SELECT DATE '0000-12-31'").fails("22008"),
        sql("SELECT CAST('0000-01-01 BC' AS DATE)").fails("22008"),
        sql("COPY y FROM STDIN")
            .copy_input("0000-01-01\n")
            .fails("22008"),
        sql("INSERT INTO y VALUES ($1)")
            .bind(&["0000-01-01"])
            .fails("22008"),
        sql("CREATE TABLE yd (d DATE DEFAULT '0000-01-01')").fails("22008"),
        sql("ALTER TABLE y ALTER COLUMN d SET DEFAULT '0000-01-01'").fails("22008"),
        sql("SELECT count(*) FROM y").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2208.
#[test]
fn should_bucket_infinity_or_distant_years_with_a_time_series_index() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, seen_at TIMESTAMP)",
        "CREATE INDEX ev_time ON ev USING time_series (seen_at) WITH (bucket_width = '1 day')",
    ]);
    let script = [
        sql("INSERT INTO ev VALUES (1, '10000-01-02 12:00:00'), (2, 'infinity')")
            .completes("INSERT 0 2"),
        sql("SELECT time_bucket('1 day', seen_at) FROM ev ORDER BY id")
            .returns(&["10000-01-02 00:00:00", "infinity"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2345.
#[test]
fn should_join_every_pair_of_temporal_types_of_derived_tables_with_using() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE k1 (k TIMESTAMP)",
        "CREATE TABLE k2 (k TIMESTAMPTZ)",
        "CREATE TABLE k3 (k DATE)",
        "INSERT INTO k1 VALUES ('2026-01-02 00:00')",
        "INSERT INTO k2 VALUES ('2026-01-02 00:00+00')",
        "INSERT INTO k3 VALUES ('2026-01-02')",
    ]);
    let pairs = [
        ("k1", "k3", "timestamp without time zone"),
        ("k3", "k1", "timestamp without time zone"),
        ("k2", "k3", "timestamp with time zone"),
        ("k3", "k2", "timestamp with time zone"),
        ("k1", "k2", "timestamp with time zone"),
        ("k2", "k1", "timestamp with time zone"),
    ];
    let script = pairs.map(|(left, right, merged)| {
        sql(&format!(
            "SELECT pg_typeof(k) FROM (SELECT k FROM {left}) x JOIN (SELECT k FROM {right}) y \
             USING (k)"
        ))
        .returns(&[merged])
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2429.
#[test]
fn should_keep_the_rows_of_a_left_join_of_both_timestamp_types_in_each_zone() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE k1 (k TIMESTAMP, a INT)",
        "CREATE TABLE k2 (k TIMESTAMPTZ, b INT)",
        "INSERT INTO k1 VALUES ('2026-01-02 00:00', 1), ('2026-01-05 00:00', 3)",
        "INSERT INTO k2 VALUES ('2026-01-02 00:00', 2), ('2026-01-07 00:00', 4)",
    ]);
    let script = [
        sql("SELECT a, b, k FROM k1 LEFT JOIN k2 USING (k) ORDER BY a").returns(&[
            "1|2|2026-01-02 00:00:00+00",
            "3|NULL|2026-01-05 00:00:00+00",
        ]),
        sql("SET TIME ZONE 'Asia/Tokyo'").completes("SET"),
        sql("SELECT a, b, k FROM k1 LEFT JOIN k2 USING (k) ORDER BY a").returns(&[
            "1|NULL|2026-01-02 00:00:00+09",
            "3|NULL|2026-01-05 00:00:00+09",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2207 for the natural join and #2254 for the full join.
#[test]
fn should_keep_the_rows_of_natural_or_full_joins_of_both_timestamp_types() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE k1 (k TIMESTAMP, a INT)",
        "CREATE TABLE k2 (k TIMESTAMPTZ, b INT)",
        "INSERT INTO k1 VALUES ('2026-01-02 00:00', 1), ('2026-01-05 00:00', 3)",
        "INSERT INTO k2 VALUES ('2026-01-02 00:00', 2), ('2026-01-07 00:00', 4)",
    ]);
    let script = [
        sql("SELECT a, b FROM k1 NATURAL JOIN k2").returns(&["1|2"]),
        sql("SELECT a, b, k FROM k1 FULL JOIN k2 USING (k) ORDER BY k").returns(&[
            "1|2|2026-01-02 00:00:00+00",
            "3|NULL|2026-01-05 00:00:00+00",
            "NULL|4|2026-01-07 00:00:00+00",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2429.
#[test]
fn should_join_both_timestamp_types_with_using_in_the_session_time_zone() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'Europe/Berlin'",
        "CREATE TABLE k1 (k TIMESTAMP, a INT)",
        "CREATE TABLE k2 (k TIMESTAMPTZ, b INT)",
        "INSERT INTO k1 VALUES ('2026-01-02 00:00', 1)",
        "INSERT INTO k2 VALUES ('2026-01-02 00:00+01', 2)",
    ]);
    let statement =
        sql("SELECT a, b, k FROM k1 JOIN k2 USING (k)").returns(&["1|2|2026-01-02 00:00:00+01"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2566.
#[test]
fn should_refuse_a_template_that_mixes_iso_or_gregorian_date_fields() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("SELECT to_date('2024 10 3', 'IYYY IW D')").fails("22007");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2589.
#[test]
fn should_subtract_every_other_temporal_type_in_the_session_time_zone() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, created TIMESTAMP, ctz TIMESTAMPTZ, d DATE)",
        "INSERT INTO e VALUES (1, '2024-01-01 10:00', '2024-01-01 12:00+00', '2024-01-01')",
    ]);
    let script = [
        sql("SELECT d - ctz, d - created FROM e").returns(&["-12:00:00|-10:00:00"]),
        sql("SELECT extract(epoch FROM now() - created) > 86400 FROM e").returns(&["t"]),
        sql("SELECT extract(epoch FROM ctz - created) = 7200 FROM e").returns(&["t"]),
        sql("SET TIME ZONE 'Asia/Kolkata'").completes("SET"),
        sql("SELECT created - ctz, ctz - d, d - ctz FROM e")
            .returns(&["-07:30:00|17:30:00|-17:30:00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2602.
#[test]
fn should_pick_the_greatest_or_least_value_of_temporal_or_uuid_columns() {
    // Arrange
    let cases = [
        ("d", "DATE", 1082, "2026-01-01", "2026-01-02"),
        ("tm", "TIME", 1083, "01:00:00", "02:00:00"),
        (
            "ts",
            "TIMESTAMP",
            1114,
            "2026-01-01 00:00:00",
            "2026-01-02 00:00:00",
        ),
        (
            "tz",
            "TIMESTAMPTZ",
            1184,
            "2026-01-01 00:00:00+00",
            "2026-01-02 00:00:00+00",
        ),
        ("iv", "INTERVAL", 1186, "1 day", "2 days"),
        (
            "u",
            "UUID",
            2950,
            "00000000-0000-0000-0000-000000000001",
            "00000000-0000-0000-0000-000000000002",
        ),
    ];
    let mut database = Database::with(&[]);
    let mut script = Vec::new();
    for (name, kind, oid, low, high) in cases {
        script.extend([
            sql(&format!(
                "CREATE TABLE g_{name} (id INT PRIMARY KEY, v {kind})"
            ))
            .completes("CREATE TABLE"),
            sql(&format!("INSERT INTO g_{name} VALUES (1, '{low}')")).completes("INSERT 0 1"),
            sql(&format!(
                "INSERT INTO g_{name} VALUES (1, '{high}') ON CONFLICT (id) DO UPDATE SET v = \
                 GREATEST(g_{name}.v, EXCLUDED.v) RETURNING v"
            ))
            .returns(&[high]),
            sql(&format!("SELECT GREATEST(v, NULL) FROM g_{name}"))
                .types(&[oid])
                .returns(&[high]),
            sql(&format!("SELECT LEAST(NULL, v) FROM g_{name}"))
                .types(&[oid])
                .returns(&[high]),
            sql(&format!(
                "UPDATE g_{name} SET v = LEAST(v, '{low}') RETURNING v"
            ))
            .returns(&[low]),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2608.
#[test]
fn should_read_an_offset_with_seconds_or_in_date_trunc() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT '2024-01-01 00:00'::timestamp AT TIME ZONE '+03:30:15'")
            .returns(&["2024-01-01 03:30:15+00"]),
        sql("SELECT date_trunc('day', '2024-01-01 01:00+00'::timestamptz, '+03:00')")
            .returns(&["2023-12-31 03:00:00+00"]),
        // As in PostgreSQL, an offset of several parts needs its colons.
        sql("SELECT '2024-01-01 00:00'::timestamp AT TIME ZONE '+0300'").fails("22023"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2608.
#[test]
fn should_read_the_sign_of_text_as_posix_or_of_intervals_as_iso() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT timezone('-05:30', '2024-01-01 00:00+00'::timestamptz)")
            .returns(&["2024-01-01 05:30:00"]),
        sql("SELECT timezone(INTERVAL '-05:30', '2024-01-01 00:00+00'::timestamptz)")
            .returns(&["2023-12-31 18:30:00"]),
        sql("SELECT '2024-01-01 00:00+00'::timestamptz AT TIME ZONE INTERVAL '+03:00'")
            .returns(&["2024-01-01 03:00:00"]),
        sql("SET TIME ZONE 3").completes("SET"),
        sql("SELECT '2024-01-01 00:00+00'::timestamptz").returns(&["2024-01-01 03:00:00+03"]),
        sql("SET TIME ZONE -3").completes("SET"),
        sql("SELECT '2024-01-01 00:00+00'::timestamptz").returns(&["2023-12-31 21:00:00-03"]),
        sql("SET TIME ZONE '-05:30'").completes("SET"),
        sql("SELECT '2024-01-01 00:00+00'::timestamptz").returns(&["2024-01-01 05:30:00+05:30"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

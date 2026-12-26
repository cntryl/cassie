//! Open issues about row values, mixed-type conditionals and typed defaults:
//! each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2007.
#[test]
fn should_compare_row_values_with_lists_as_well_as_comparison_operators() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r (id INT PRIMARY KEY, b BIGINT, ts TIMESTAMP, t TEXT, code \
             VARCHAR(3), p NUMERIC(6,2), d DATE)",
        "INSERT INTO r VALUES (1, 2, '2026-01-01', 'a', 'abc', 12.34, '2026-01-01'), \
             (3, 4, '2026-01-02', 'b', NULL, NULL, NULL), (5, NULL, '2026-01-03', NULL, \
             'z', 1, '2026-02-01')",
    ]);
    let script = [
        sql("SELECT id FROM r WHERE (id, b) IN ((1, 2), (3, 4)) ORDER BY id").returns(&["1", "3"]),
        sql("SELECT id FROM r WHERE (id, b) NOT IN ((1, 2), (3, 4)) ORDER BY id").returns(&["5"]),
        sql("SELECT id FROM r WHERE (id, b) IN ((1, 2), (5, NULL)) ORDER BY id").returns(&["1"]),
        sql("SELECT id FROM r WHERE (ts, id) < (TIMESTAMP '2026-01-02', 5) ORDER BY id")
            .returns(&["1", "3"]),
        sql("SELECT id FROM r WHERE (ts, id) > (TIMESTAMP '2026-01-02', 3) ORDER BY id")
            .returns(&["5"]),
        sql("SELECT id FROM r WHERE (ts, id) <= (TIMESTAMP '2026-01-02', 3) ORDER BY id")
            .returns(&["1", "3"]),
        sql("SELECT id FROM r WHERE (ts, id) >= (TIMESTAMP '2026-01-02', 3) ORDER BY id")
            .returns(&["3", "5"]),
        sql("SELECT id FROM r WHERE (t, id) = ('b', 3) ORDER BY id").returns(&["3"]),
        sql("SELECT id FROM r WHERE (t, id) <> ('b', 3) ORDER BY id").returns(&["1", "5"]),
        sql("SELECT id FROM r WHERE (d, id) < (DATE '2026-01-02', 0) ORDER BY id").returns(&["1"]),
        sql("SELECT id FROM r WHERE (b, id) > (2, 0) ORDER BY id").returns(&["1", "3"]),
        sql(
            "SELECT (1, NULL) = (2, NULL), (1, NULL) = (1, NULL), (1, 2) < (1, NULL), \
             (1, 2) IN ((3, NULL), (1, 2))",
        )
        .returns(&["f|NULL|NULL|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2007.
#[test]
fn should_give_a_quoted_literal_the_type_of_the_other_operands() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r (id INT PRIMARY KEY, b BIGINT, ts TIMESTAMP, t TEXT, code \
             VARCHAR(3), p NUMERIC(6,2), d DATE)",
        "INSERT INTO r VALUES (1, 2, '2026-01-01', 'a', 'abc', 12.34, '2026-01-01'), \
             (3, 4, '2026-01-02', 'b', NULL, NULL, NULL), (5, NULL, '2026-01-03', NULL, \
             'z', 1, '2026-02-01')",
    ]);
    let script = [
        sql("SELECT id, coalesce(b, '0') FROM r ORDER BY id").returns(&["1|2", "3|4", "5|0"]),
        sql("SELECT id, CASE WHEN id = 1 THEN b ELSE '0' END FROM r ORDER BY id")
            .returns(&["1|2", "3|0", "5|0"]),
        sql("SELECT id, greatest(b, '7'), least(b, '3') FROM r ORDER BY id")
            .returns(&["1|7|2", "3|7|3", "5|7|3"]),
        sql(
            "SELECT greatest(code, 'long text'), nullif(code, 'long text'), \
             coalesce(NULL, p, '1.23456') FROM r WHERE id = 1",
        )
        .returns(&["long text|abc|12.34"]),
        sql("SELECT coalesce(b, 'x') FROM r").fails("22P02"),
        sql("SELECT CASE WHEN id = 1 THEN b ELSE 'x' END FROM r").fails("22P02"),
        sql("SELECT greatest(b, 'x') FROM r").fails("22P02"),
        sql("SELECT least(b, 'x') FROM r").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2007.
#[test]
fn should_order_dates_as_well_as_timestamps_with_greatest_as_well_as_least() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r (id INT PRIMARY KEY, b BIGINT, ts TIMESTAMP, t TEXT, code \
             VARCHAR(3), p NUMERIC(6,2), d DATE)",
        "INSERT INTO r VALUES (1, 2, '2026-01-01', 'a', 'abc', 12.34, '2026-01-01'), \
             (3, 4, '2026-01-02', 'b', NULL, NULL, NULL), (5, NULL, '2026-01-03', NULL, \
             'z', 1, '2026-02-01')",
    ]);
    let script = [sql(
        "SELECT id, greatest(d, '2026-01-15'), least(ts, TIMESTAMP '2026-01-02'), \
             greatest(ts, '2025-01-01') FROM r ORDER BY id",
    )
    .returns(&[
        "1|2026-01-15|2026-01-01 00:00:00|2026-01-01 00:00:00",
        "3|2026-01-15|2026-01-02 00:00:00|2026-01-02 00:00:00",
        "5|2026-02-01|2026-01-02 00:00:00|2026-01-03 00:00:00",
    ])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2007.
#[test]
fn should_accept_a_typed_literal_as_a_column_default() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "CREATE TABLE dd (id INT, d DATE DEFAULT DATE '2026-01-01', ts TIMESTAMP \
             DEFAULT TIMESTAMP '2026-01-01 10:00', n NUMERIC DEFAULT NUMERIC '1.50', i \
             INTERVAL DEFAULT INTERVAL '1 day')",
        )
        .completes("CREATE TABLE"),
        sql("INSERT INTO dd (id) VALUES (1)").completes("INSERT 0 1"),
        sql("ALTER TABLE dd ADD COLUMN e DATE DEFAULT DATE '2026-02-02'").completes("ALTER TABLE"),
        sql("ALTER TABLE dd ALTER COLUMN d SET DEFAULT DATE '2026-03-03'").completes("ALTER TABLE"),
        sql("INSERT INTO dd (id) VALUES (2)").completes("INSERT 0 1"),
        sql("SELECT * FROM dd ORDER BY id").returns(&[
            "1|2026-01-01|2026-01-01 10:00:00|1.50|1 day|2026-02-02",
            "2|2026-03-03|2026-01-01 10:00:00|1.50|1 day|2026-02-02",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2007.
#[test]
fn should_format_integers_in_hexadecimal() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_hex(255), to_hex(-1)")
            .returns(&["ff|ffffffff"])
            .types(&[25, 25]),
        sql("SELECT to_hex(255::bigint), to_hex(-1::bigint)").returns(&["ff|ffffffffffffffff"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2007.
#[test]
fn should_round_a_float_that_is_assigned_to_an_integer_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE ai (id INT, v INT)"]);
    let script = [
        sql("INSERT INTO ai VALUES (1, 2.6::float8), (2, 2.5::float8), (3, -3.5::float8)")
            .completes("INSERT 0 3"),
        sql("SELECT id, v FROM ai ORDER BY id").returns(&["1|3", "2|2", "3|-4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

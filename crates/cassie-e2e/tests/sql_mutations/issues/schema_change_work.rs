//! How many rows schema changes and foreign key checks read. Rows that a
//! statement reads are counted by the storage adapter; no test measures time.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// The rows that `sql` reads.
fn rows_read(fixture: &SqlFixture, sql: &str) -> u64 {
    let midge = &fixture.cassie.midge;
    let before = midge.query_scan_entries_for_diagnostics();
    let _ = fixture.rows(sql);
    midge.query_scan_entries_for_diagnostics() - before
}

/// A table `t` with `rows` rows in two integer columns.
fn integer_table(rows: u64) -> SqlFixture {
    sql_fixture(
        "schema-change-work",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, g INT)",
            &format!("INSERT INTO t SELECT x, x FROM generate_series(1, {rows}) AS s(x)"),
        ],
    )
}

/// Refs #2359 and #2095.
#[test]
fn should_change_a_column_type_reading_each_row_a_bounded_number_of_times() {
    // Arrange
    let sizes = [100_u64, 200];

    // Act
    let reads = sizes.map(|rows| {
        let fixture = integer_table(rows);
        let read = rows_read(&fixture, "ALTER TABLE t ALTER COLUMN g TYPE BIGINT");
        let kept = fixture.rows("SELECT count(*) FROM t WHERE g = id");
        (read, kept)
    });

    // Assert
    for (rows, (read, kept)) in sizes.iter().zip(reads) {
        let expected = i64::try_from(*rows).expect("row count");
        assert_eq!(kept, [[Value::Int64(expected)]], "{rows} rows");
        assert!(read <= rows * 20, "{read} rows read to change {rows} rows");
    }
}

/// Refs #2095.
#[test]
fn should_change_a_column_type_directly_after_dropping_its_index() {
    // Arrange
    let fixture = integer_table(200);
    let _ = fixture.rows("CREATE INDEX t_g ON t (g)");
    let _ = fixture.rows("DROP INDEX t_g");

    // Act
    let changed = fixture.execute("ALTER TABLE t ALTER COLUMN g TYPE BIGINT");

    // Assert
    assert_eq!(changed.err().map(|error| error.to_string()), None);
}

/// Refs #2452. This counts rows that are read through table scans; work that
/// the storage engine does inside a commit is not counted.
#[test]
fn should_add_a_column_with_a_default_reading_rows_in_proportion_to_the_table() {
    // Arrange
    let sizes = [2_000_u64, 4_000];

    // Act
    let reads = sizes.map(|rows| {
        let fixture = integer_table(rows);
        let read = rows_read(&fixture, "ALTER TABLE t ADD COLUMN z INT DEFAULT 5");
        (read, fixture.rows("SELECT count(*) FROM t WHERE z = 5"))
    });

    // Assert
    for (rows, (read, filled)) in sizes.iter().zip(reads) {
        let expected = i64::try_from(*rows).expect("row count");
        assert_eq!(filled, [[Value::Int64(expected)]], "{rows} rows");
        assert!(read <= rows * 4, "{read} rows read to fill {rows} rows");
    }
}

/// Rows of the table whose unused column [`rows_read_by_column_change`] changes.
const WIDE_ROWS: u64 = 1_000;

/// The rows that `change` reads on a table with or without four indexes that do
/// not name `legacy_note`.
fn rows_read_by_column_change(change: &str, indexed: bool) -> u64 {
    let fixture = sql_fixture(
        "unused-column-change",
        &[
            "CREATE TABLE orders (id INT PRIMARY KEY, a INT, b TEXT, c TIMESTAMP, legacy_note TEXT)",
            &format!(
                "INSERT INTO orders SELECT x, x, 'b', TIMESTAMP '2026-01-01 00:00:00', 'n' \
                 FROM generate_series(1, {WIDE_ROWS}) AS s(x)"
            ),
        ],
    );
    if indexed {
        for index in [
            "CREATE INDEX orders_a ON orders (a)",
            "CREATE INDEX orders_b ON orders (b) INCLUDE (a)",
            "CREATE INDEX orders_low ON orders (lower(b)) WHERE a > 0",
            "CREATE INDEX orders_c ON orders USING time_series (c) WITH (bucket_width = '1 hour')",
        ] {
            let _ = fixture.rows(index);
        }
    }
    rows_read(&fixture, change)
}

/// Refs #2051.
#[test]
fn should_not_read_the_table_for_indexes_that_do_not_use_a_changed_column() {
    for change in [
        "ALTER TABLE orders DROP COLUMN legacy_note",
        "ALTER TABLE orders RENAME COLUMN legacy_note TO note",
    ] {
        // Arrange
        let without_indexes = rows_read_by_column_change(change, false);

        // Act
        let with_indexes = rows_read_by_column_change(change, true);

        // Assert
        assert!(
            with_indexes <= without_indexes + WIDE_ROWS / 2,
            "{change}: {with_indexes} rows read with indexes, {without_indexes} without"
        );
    }
}

/// Refs #2051.
#[test]
fn should_answer_from_indexes_that_name_a_renamed_column_as_well_as_from_the_others() {
    // Arrange
    let fixture = sql_fixture(
        "renamed-index-column",
        &[
            "CREATE TABLE orders (id INT PRIMARY KEY, a INT, b TEXT, c TIMESTAMP, d INT)",
            "INSERT INTO orders SELECT x, x % 50, 'B' || x % 40, \
             TIMESTAMP '2026-01-01 00:00:00' + x * INTERVAL '1 minute', x \
             FROM generate_series(1, 2000) AS s(x)",
            "CREATE INDEX orders_b ON orders (b) INCLUDE (d)",
            "CREATE INDEX orders_low ON orders (lower(b)) WHERE d > 1000",
            "CREATE UNIQUE INDEX orders_d ON orders (d)",
            "CREATE INDEX orders_a ON orders (a)",
            "CREATE INDEX orders_c ON orders USING time_series (c) WITH (bucket_width = '1 hour')",
        ],
    );
    let questions = |b: &str, c: &str, d: &str| {
        [
            format!("SELECT sum({d}), count(*) FROM orders WHERE {b} = 'B7'"),
            format!("SELECT count(*) FROM orders WHERE lower({b}) = 'b7' AND {d} > 1000"),
            format!("SELECT id FROM orders WHERE {d} = 77"),
            "SELECT count(*), min(id) FROM orders WHERE a = 7".to_owned(),
            format!(
                "SELECT count(*), max(id) FROM orders WHERE {c} >= '2026-01-01T05:00:00Z' \
                 AND {c} < '2026-01-01T06:00:00Z'"
            ),
        ]
        .map(|question| fixture.rows(&question))
    };
    let before = questions("b", "c", "d");

    // Act
    for column in ["b", "c", "d"] {
        let _ = fixture.rows(&format!(
            "ALTER TABLE orders RENAME COLUMN {column} TO new_{column}"
        ));
    }
    let _ = fixture.rows("INSERT INTO orders VALUES (2001, 7, 'B7', '2026-01-01 05:30:00', 2001)");
    let after = questions("new_b", "new_c", "new_d");
    let duplicate = fixture.execute("INSERT INTO orders VALUES (2002, 7, 'B7', NULL, 77)");

    // Assert
    let int = |value: i64| Value::Int64(value);
    assert_eq!(before[3], [[int(40), int(7)]]);
    assert_eq!(after[3], [[int(41), int(7)]]);
    assert_eq!(before[1], [[int(25)]]);
    assert_eq!(after[1], [[int(26)]]);
    assert_eq!(after[2], before[2]);
    assert_eq!(before[4], [[int(60), int(359)]]);
    assert_eq!(after[4], [[int(61), int(2001)]]);
    assert_eq!(after[0][0][1], int(51));
    assert_eq!(
        duplicate.err().map(|error| error.sql_state().to_owned()),
        Some("23505".to_owned())
    );
}

/// Refs #1872.
#[test]
fn should_not_load_a_json_parent_table_once_for_each_child_row() {
    // Arrange
    let parents = 500_u64;
    let values = |count: u64, row: &dyn Fn(u64) -> String| {
        (1..=count).map(row).collect::<Vec<_>>().join(", ")
    };
    let fixture = sql_fixture(
        "json-parent-lookups",
        &[
            "CREATE TABLE p (id JSONB PRIMARY KEY)",
            "CREATE TABLE c (id INT PRIMARY KEY, p JSONB REFERENCES p (id))",
            &format!(
                "INSERT INTO p VALUES {}",
                values(parents, &|n| format!("('{{\"k\": {n}}}')"))
            ),
        ],
    );
    let children = values(40, &|n| format!("({n}, '{{\"k\": {n}}}')"));

    // Act
    let read = rows_read(&fixture, &format!("INSERT INTO c VALUES {children}"));

    // Assert
    let missing = fixture.execute("INSERT INTO c VALUES (41, '{\"k\": 0}')");
    assert_eq!(
        missing.err().map(|error| error.sql_state().to_owned()),
        Some("23503".to_owned())
    );
    assert!(
        read <= parents * 2,
        "{read} rows read for 40 children of {parents} parents"
    );
}

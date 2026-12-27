//! How many stored rows a joined write reads: each test shows the right
//! behavior.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// A write rebuilds the row hashes of a smaller table at once, which reads all of
/// its rows whatever the write itself has read.
const SMALL: i32 = 1_100;
const LARGE: i32 = 2_500;

/// `t` holds `rows` rows. `k` equals the key and has its own index.
fn table_of(rows: i32) -> SqlFixture {
    let insert =
        format!("INSERT INTO t SELECT g.i, g.i, 0, 0 FROM generate_series(1, {rows}) AS g(i)");
    sql_fixture(
        "issue-dml-reads",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT, total BIGINT)",
            "CREATE INDEX t_k ON t (k)",
            "CREATE TABLE src (id INT, v INT)",
            "CREATE TABLE lines (t_id INT, n INT)",
            "INSERT INTO src VALUES (3, 30), (7, 70)",
            "INSERT INTO lines VALUES (7, 1), (7, 2)",
            &insert,
        ],
    )
}

/// Runs `write` against a table of `rows` rows. Returns the scan entries that it
/// read and the rows that it changed.
fn entries_read_by(write: &str, rows: i32) -> (u64, Vec<String>) {
    let fixture = table_of(rows);
    let before = fixture.cassie.midge.query_scan_entries_for_diagnostics();
    fixture.execute(write).expect(write);
    let entries = fixture.cassie.midge.query_scan_entries_for_diagnostics() - before;
    let changed = fixture.rows("SELECT id, v, total FROM t WHERE id IN (3, 7) ORDER BY id");
    (
        entries,
        changed.iter().map(|row| format!("{row:?}")).collect(),
    )
}

/// Describes each write that reads more of a large table than of a small one.
fn reads_that_grow(writes: &[&str]) -> Vec<String> {
    writes
        .iter()
        .filter_map(|write| {
            let (small, changed_small) = entries_read_by(write, SMALL);
            let (large, changed_large) = entries_read_by(write, LARGE);
            assert_eq!(changed_large, changed_small, "{write}");
            (large > small).then(|| format!("{write}: {small} entries, then {large}"))
        })
        .collect()
}

/// Refs #2033. A keyed update is the control that the counter follows the rows
/// that are read.
#[test]
fn should_read_only_the_named_row_of_a_keyed_update() {
    // Arrange
    let writes = ["UPDATE t SET v = 1 WHERE id = 7"];

    // Act
    let grown = reads_that_grow(&writes);

    // Assert
    assert!(grown.is_empty(), "{grown:#?}");
}

/// Refs #2033.
#[test]
fn should_read_only_the_joined_rows_of_an_update_from_a_batch() {
    // Arrange
    let writes = [
        "UPDATE t SET v = src.v FROM src WHERE t.id = src.id",
        "UPDATE t SET v = src.v FROM src WHERE t.k = src.id",
    ];

    // Act
    let grown = reads_that_grow(&writes);

    // Assert
    assert!(grown.is_empty(), "{grown:#?}");
}

/// Refs #2033.
#[test]
fn should_read_only_the_joined_rows_of_a_delete_as_well_as_a_merge() {
    // Arrange
    let writes = [
        "DELETE FROM t USING src WHERE t.id = src.id",
        "MERGE INTO t USING src ON t.id = src.id WHEN MATCHED THEN UPDATE SET v = src.v",
    ];

    // Act
    let grown = reads_that_grow(&writes);

    // Assert
    assert!(grown.is_empty(), "{grown:#?}");
}

/// Refs #2033.
#[test]
fn should_read_only_the_keyed_row_of_a_write_with_a_subquery() {
    // Arrange
    let writes = [
        "UPDATE t SET total = (SELECT sum(n) FROM lines WHERE lines.t_id = 7) WHERE id = 7",
        "DELETE FROM t WHERE id = 7 AND EXISTS (SELECT 1 FROM lines WHERE lines.t_id = 7)",
    ];

    // Act
    let grown = reads_that_grow(&writes);

    // Assert
    assert!(grown.is_empty(), "{grown:#?}");
}

/// Refs #2033. Duplicate source rows, NULL keys and rows of the own
/// transaction answer as they do without a narrowed read.
#[test]
fn should_keep_the_results_of_joined_writes_over_own_changes() {
    // Arrange
    let fixture = table_of(20);
    for sql in [
        "INSERT INTO src VALUES (3, 30), (NULL, 90), (900, 9)",
        "BEGIN",
        "INSERT INTO t VALUES (900, 900, 0, 0)",
        "UPDATE t SET k = 1000 WHERE id = 7",
        "UPDATE t SET v = src.v FROM src WHERE t.id = src.id",
    ] {
        fixture.execute(sql).expect(sql);
    }

    // Act
    let repeated = fixture
        .error("MERGE INTO t USING src ON t.id = src.id WHEN MATCHED THEN UPDATE SET v = src.v");
    fixture.execute("ROLLBACK").expect("rollback");
    fixture.execute("BEGIN").expect("begin");
    fixture
        .execute("INSERT INTO t VALUES (900, 900, 9, 0)")
        .expect("own row");
    fixture
        .execute("DELETE FROM t USING src WHERE t.id = src.id")
        .expect("delete");
    fixture.execute("COMMIT").expect("commit");

    // Assert
    assert_eq!(repeated.sql_state(), "21000");
    assert_eq!(
        fixture.rows("SELECT id FROM t WHERE id IN (3, 7, 900)"),
        [] as [Vec<cassie::types::Value>; 0]
    );
}

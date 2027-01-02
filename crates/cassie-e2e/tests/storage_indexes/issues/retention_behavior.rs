//! Scheduled retention of a table that is larger than one batch.

use crate::support_sql::canonical_test_collection;
use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;
use cassie_runtime::QueryResult;
use serde_json::json;

/// Refs #2085.
#[test]
fn should_delete_an_expired_row_behind_more_fresh_rows_than_one_batch_reads() {
    // Arrange
    let fixture = sql_fixture(
        "retention-last-row",
        &[
            "CREATE TABLE events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
            "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
            "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
        ],
    );
    let rows = (0..257)
        .map(|id| {
            let day = if id == 256 {
                "2026-01-01"
            } else {
                "2026-01-02"
            };
            let row = json!({"id": id, "event_at": format!("{day}T12:00:00Z")});
            (Some(format!("row-{id:03}")), row)
        })
        .collect();
    fixture
        .cassie
        .midge
        .put_documents(&canonical_test_collection(&fixture.cassie, "events"), rows)
        .expect("store the rows in the order of their ids");

    // Act
    let enforced = fixture.execute("ENFORCE RETENTION POLICY keep DUE AT '2026-01-03T00:00:00Z'");

    // Assert
    assert_eq!(
        enforced.as_ref().map(QueryResult::command).ok(),
        Some("ENFORCE RETENTION 1"),
        "the only expired row is the last one of 257"
    );
    assert_eq!(
        fixture.rows("SELECT count(*) FROM events WHERE event_at < '2026-01-02'"),
        [[Value::Int64(0)]]
    );
}

/// Refs #2085. The rows that a run reads with and without a time-series index.
#[test]
fn should_read_only_expired_rows_of_a_table_with_a_time_series_index() {
    // Arrange
    let fixture = sql_fixture(
        "retention-indexed-reads",
        &[
            "CREATE TABLE events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
            "CREATE INDEX events_at ON events USING time_series (event_at)",
            "INSERT INTO events SELECT n, TIMESTAMP '2026-01-02 12:00:00' FROM generate_series(1, 600) n",
            "INSERT INTO events VALUES (601, '2026-01-01 12:00:00')",
            "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
            "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
        ],
    );
    let before = fixture.cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    let enforced = fixture.execute("ENFORCE RETENTION POLICY keep DUE AT '2026-01-03T00:00:00Z'");
    let read = fixture.cassie.midge.query_scan_entries_for_diagnostics() - before;

    // Assert
    assert_eq!(
        enforced.as_ref().map(QueryResult::command).ok(),
        Some("ENFORCE RETENTION 1")
    );
    assert!(read < 100, "{read} rows of 601 were read");
}

/// Refs #2085. A foreign key keeps the oldest rows, which stay in front of
/// every batch that the index gives.
#[test]
fn should_finish_a_window_through_the_index_when_a_foreign_key_keeps_the_oldest_rows() {
    // Arrange
    let mut outcomes = Vec::new();
    for kept in [10, 300] {
        let fixture = sql_fixture(
            "retention-kept-rows",
            &[
                "CREATE TABLE events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
                "CREATE TABLE marks (event INT REFERENCES events(id) ON DELETE RESTRICT)",
                "CREATE INDEX events_at ON events USING time_series (event_at)",
                "INSERT INTO events SELECT n, TIMESTAMP '2026-01-01 00:00:00' + n * INTERVAL '1 second' FROM generate_series(1, 700) n",
                &format!("INSERT INTO marks SELECT n FROM generate_series(1, {kept}) n"),
                "INSERT INTO events VALUES (701, '-infinity'), (702, 'infinity'), (703, '2026-01-02 00:00:00')",
                "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
                "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
            ],
        );

        // Act
        for _ in 0..8 {
            fixture
                .execute("ENFORCE RETENTION POLICY keep DUE AT '2026-01-03T00:00:00Z'")
                .expect("enforce the window");
        }
        outcomes.push((
            fixture.rows("SELECT count(*), max(id) FROM events WHERE id < 702"),
            fixture.rows("SELECT count(*) FROM events WHERE id >= 702"),
            fixture.rows("SELECT last_deleted_rows, last_skipped_rows, pending_cutoff IS NULL FROM pg_catalog.pg_retention_policies"),
        ));
    }

    // Assert
    let int = Value::Int64;
    let expected = [10, 300].map(|kept| {
        (
            vec![vec![int(kept), int(kept)]],
            vec![vec![int(2)]],
            vec![vec![int(701 - kept), int(kept), Value::Bool(true)]],
        )
    });
    assert_eq!(outcomes, expected);
}

/// Refs #2085. Partitions, whole pages and equal instants must not change what
/// a window deletes.
#[test]
fn should_preserve_retention_results_when_a_partitioned_time_series_index_is_present() {
    // Arrange
    let mut outcomes = Vec::new();
    for index in [
        "SELECT 1",
        "CREATE INDEX events_at ON events USING time_series (event_at) WITH (bucket_width = '1 hour', partition_by = 'tenant')",
    ] {
        let fixture = sql_fixture(
            "retention-partitions",
            &[
                "CREATE TABLE events (id INT PRIMARY KEY, tenant TEXT NOT NULL, event_at TIMESTAMP NOT NULL)",
                index,
                "INSERT INTO events SELECT n, 't' || (n % 5), TIMESTAMP '2026-01-02 02:00:00' - (n * 7919 % 640) * INTERVAL '1 minute' FROM generate_series(1, 1400) n",
                "INSERT INTO events SELECT 2000 + n, 'one', TIMESTAMP '2026-01-01 23:59:59.999999' FROM generate_series(1, 256) n",
                "INSERT INTO events VALUES (3000, 'one', '2026-01-02 00:00:00'), (3001, 'only', '-infinity')",
                "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
                "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
            ],
        );

        // Act
        for _ in 0..12 {
            fixture
                .execute("ENFORCE RETENTION POLICY keep DUE AT '2026-01-03T00:00:00Z'")
                .expect("enforce the window");
        }
        outcomes.push((
            fixture.rows("SELECT id FROM events ORDER BY id"),
            fixture.rows("SELECT last_deleted_rows, last_skipped_rows, pending_cutoff IS NULL FROM pg_catalog.pg_retention_policies"),
            fixture.rows("SELECT count(*) FROM events WHERE event_at < '2026-01-02'"),
        ));
    }

    // Assert
    assert_eq!(outcomes[0], outcomes[1]);
    assert_eq!(outcomes[1].2, [[Value::Int64(0)]]);
}

/// Refs #2879.
#[test]
fn should_count_expired_rows_that_a_cascade_of_the_enforcement_removed_first() {
    for rows in [
        "(1, NULL, '2026-01-01'), (2, 1, '2026-01-01')",
        "(1, 2, '2026-01-01'), (2, NULL, '2026-01-01')",
        "(1, 2, '2026-01-01'), (2, 1, '2026-01-01')",
    ] {
        for at in ["AT", "DUE AT"] {
            // Arrange
            let fixture = sql_fixture(
                "retention-cascaded-rows",
                &[
                    "CREATE TABLE events (id INT PRIMARY KEY, parent INT, event_at TIMESTAMP)",
                    &format!("INSERT INTO events VALUES {rows}"),
                    "ALTER TABLE events ADD FOREIGN KEY (parent) REFERENCES events (id) \
                     ON DELETE CASCADE",
                    "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
                ],
            );
            if at == "DUE AT" {
                fixture
                    .execute(
                        "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
                    )
                    .expect("schedule");
            }

            // Act
            let enforced = fixture.execute(&format!(
                "ENFORCE RETENTION POLICY keep {at} '2026-01-03T00:00:00Z'"
            ));

            // Assert
            assert_eq!(
                enforced.as_ref().map(QueryResult::command).ok(),
                Some("ENFORCE RETENTION 2"),
                "{at} of {rows}"
            );
        }
    }
}

//! An index build, or another statement that reads every row, that is canceled
//! while it reads the table.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie_runtime::controls::QueryCancellationHandle;
use std::sync::atomic::{AtomicBool, Ordering};

const ROWS: u64 = 12_000;
/// The largest number of rows that a build handles at once.
const BATCH: u64 = 5_000;
/// Builds that read every row of the table.
const BUILDS: [&str; 5] = [
    "CREATE INDEX b_scalar ON b (v)",
    "CREATE UNIQUE INDEX b_unique ON b (id, v)",
    "CREATE INDEX b_column ON b USING column (v)",
    "CREATE INDEX b_text ON b USING fulltext (body)",
    "CREATE INDEX b_time ON b USING time_series (seen_at) WITH (bucket_width = '1 hour')",
];

/// Other statements of the issue that read every row of the table.
const OTHER_WORK: [&str; 3] = [
    "REINDEX TABLE b",
    "ALTER TABLE b ADD COLUMN z INT DEFAULT 5",
    "ALTER TABLE b ADD CONSTRAINT b_v CHECK (v > 0)",
];

/// A table of [`ROWS`] rows.
fn filled_table() -> SqlFixture {
    sql_fixture(
        "canceled-index-build",
        &[
            "CREATE TABLE b (id INT PRIMARY KEY, v INT, body TEXT, seen_at TIMESTAMP)",
            &format!(
                "INSERT INTO b SELECT x, x, 'alpha', TIMESTAMP '2026-01-01 00:00:00' \
                 FROM generate_series(1, {ROWS}) AS s(x)"
            ),
        ],
    )
}

/// Cancels `build` as soon as it has read a row. Returns how the statement
/// ends and how many rows it read after the cancellation.
fn cancel_during_the_scan(build: &str) -> (String, u64) {
    let fixture = filled_table();
    if build.starts_with("REINDEX") {
        let _ = fixture.rows("CREATE INDEX b_old ON b (v)");
    }
    cancel_in(&fixture, build)
}

fn cancel_in(fixture: &SqlFixture, build: &str) -> (String, u64) {
    let midge = &fixture.cassie.midge;
    let before = midge.query_scan_entries_for_diagnostics();
    let statement = QueryCancellationHandle::new();
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let read_at_cancel = scope.spawn(|| loop {
            let read = midge.query_scan_entries_for_diagnostics();
            if read > before || ended.load(Ordering::Acquire) {
                statement.cancel();
                return read;
            }
            std::hint::spin_loop();
        });
        let result = fixture.cassie.execute_sql_with_cancellation(
            &fixture.session,
            build,
            vec![],
            &statement,
        );
        ended.store(true, Ordering::Release);
        let read_at_cancel = read_at_cancel.join().expect("the watcher ends");
        (
            result.map_or_else(|error| error.sql_state().to_owned(), |_| "ok".to_owned()),
            midge.query_scan_entries_for_diagnostics() - read_at_cancel,
        )
    })
}

/// Refs #2447.
#[test]
fn should_stop_a_canceled_index_build_at_the_next_batch_of_rows() {
    // Arrange
    let expected = BUILDS.map(|build| (build, "57014", true));

    // Act
    let outcomes = BUILDS.map(cancel_during_the_scan);

    // Assert
    let mut stopped = Vec::new();
    for (build, (ended, rows_read)) in BUILDS.iter().zip(&outcomes) {
        stopped.push((*build, ended.as_str(), *rows_read <= BATCH));
    }
    assert_eq!(
        stopped, expected,
        "(SQLSTATE, rows read after the cancellation): {outcomes:?}"
    );
}

/// Refs #2447.
#[test]
fn should_stop_other_canceled_statements_at_the_next_batch_of_rows() {
    // Arrange
    let expected = OTHER_WORK.map(|statement| (statement, "57014", true));

    // Act
    let outcomes = OTHER_WORK.map(cancel_during_the_scan);

    // Assert
    let mut stopped = Vec::new();
    for (statement, (ended, rows_read)) in OTHER_WORK.iter().zip(&outcomes) {
        stopped.push((*statement, ended.as_str(), *rows_read <= BATCH));
    }
    assert_eq!(
        stopped, expected,
        "(SQLSTATE, rows read after the cancellation): {outcomes:?}"
    );
}

/// Refs #2447 and #2200.
#[test]
fn should_leave_nothing_of_a_canceled_index_build() {
    // Arrange
    let indexes = "SELECT indexname FROM pg_indexes WHERE tablename = 'b' ORDER BY 1";

    for build in BUILDS {
        let fixture = filled_table();
        let before = fixture.rows(indexes);

        // Act
        let (ended, _) = cancel_in(&fixture, build);

        // Assert
        assert_eq!(ended, "57014", "{build}");
        assert_eq!(fixture.rows(indexes), before, "{build}");
        let _ = fixture.rows(build);
    }
}

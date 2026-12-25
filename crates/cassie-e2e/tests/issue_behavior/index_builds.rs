//! An index build whose statement is canceled while it reads the table.

use crate::support_sql_fixture::sql_fixture;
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

/// Cancels `build` as soon as it has read a row. Returns how the statement
/// ends and how many rows it read after the cancellation.
fn cancel_during_the_scan(build: &str) -> (String, u64) {
    let fixture = sql_fixture(
        "canceled-index-build",
        &[
            "CREATE TABLE b (id INT PRIMARY KEY, v INT, body TEXT, seen_at TIMESTAMP)",
            &format!(
                "INSERT INTO b SELECT x, x, 'alpha', TIMESTAMP '2026-01-01 00:00:00' \
                 FROM generate_series(1, {ROWS}) AS s(x)"
            ),
        ],
    );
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

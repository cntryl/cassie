//! What a `COPY` in autocommit reads after its write: each test shows the right
//! behavior.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{limited_cassie, reaches, WaitingSession};
use cassie::app::Cassie;
use std::fmt::Write as _;
use std::future::Future;

const BATCH: usize = 200;
const TIME_INDEX: &str = "CREATE INDEX loaded_at ON loaded USING time_series (at) WITH \
     (bucket_width = '1 hour')";
const TOTAL: &str = "SELECT count(*), sum(amount) FROM loaded \
     WHERE at >= '2026-01-01 00:00:00' AND at < '2026-01-01 01:00:00'";

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime")
        .block_on(scenario)
}

/// Loads one batch of rows of one hour, numbered from `first`.
async fn copy_batch(session: &mut WaitingSession, first: usize) {
    let mut data = String::new();
    for id in first..first + BATCH {
        writeln!(data, "{id}\t2026-01-01 00:00:01\t1").expect("write to a string");
    }
    session
        .send(vec![
            wire::simple_query_frame("COPY loaded (id, at, amount) FROM STDIN"),
            wire::copy_data_frame(data.as_bytes()),
            wire::copy_done_frame(),
        ])
        .await;
    let frames = session.answer().await;
    assert_eq!(wire::error_code(&frames), None, "COPY");
}

async fn session_with_table(cassie: &Cassie, statements: &[&str]) -> WaitingSession {
    let addr = wire::spawn_server(cassie.clone()).await.addr;
    let mut session = WaitingSession::connect(addr).await;
    let create = "CREATE TABLE loaded (id INT, at TIMESTAMP, amount INT)";
    for sql in [create].iter().chain(statements) {
        assert_eq!(wire::error_code(&session.run(sql).await), None, "{sql}");
    }
    session
}

async fn wait_for_statistics(cassie: &Cassie, rows: u64) {
    let table = crate::support_sql::canonical_test_collection(cassie, "loaded");
    assert!(
        reaches(|| {
            cassie
                .catalog
                .get_cardinality_stats(&table)
                .is_some_and(|stats| {
                    stats.hydrated && stats.row_count == rows && !stats.fields.is_empty()
                })
        })
        .await,
        "expected exact planner statistics for {rows} rows"
    );
}

/// The scan entries that each of two equal batches reads.
fn entries_of_two_batches(statements: &[&str]) -> [u64; 2] {
    run(async {
        let cassie = limited_cassie(2);
        let mut session = session_with_table(&cassie, statements).await;
        let mut entries = [0; 2];
        for (batch, read) in entries.iter_mut().enumerate() {
            let before = cassie.midge.query_scan_entries_for_diagnostics();
            copy_batch(&mut session, batch * BATCH).await;
            if batch == 0 {
                wait_for_statistics(&cassie, BATCH as u64).await;
            }
            *read = cassie.midge.query_scan_entries_for_diagnostics() - before;
        }
        entries
    })
}

/// Refs #2048.
#[test]
fn should_read_no_more_rows_for_a_second_equal_copy_batch() {
    // Arrange
    let tables: [&[&str]; 2] = [&[], &[TIME_INDEX]];

    // Act
    let entries = tables.map(entries_of_two_batches);

    // Assert
    for [first, second] in entries {
        assert!(
            second <= first,
            "the first batch read {first} entries, the second {second}: {entries:?}"
        );
    }
}

/// Refs #2701.
#[test]
fn should_rebuild_planner_statistics_only_after_a_table_has_doubled() {
    // Arrange
    let cassie = limited_cassie(2);
    let submitted = || {
        cassie.metrics()["cardinality"]["copy_refresh_submitted"]
            .as_u64()
            .expect("COPY refresh submissions")
    };

    // Act
    let counts = run(async {
        let mut session = session_with_table(&cassie, &[]).await;
        let mut counts = [0; 3];
        for (batch, count) in counts.iter_mut().enumerate() {
            let before = submitted();
            copy_batch(&mut session, batch * BATCH).await;
            *count = submitted() - before;
            if batch != 1 {
                wait_for_statistics(&cassie, ((batch + 1) * BATCH) as u64).await;
            }
        }
        counts
    });

    // Assert
    assert_eq!(counts, [1, 0, 1]);
}

/// Refs #2048.
#[test]
fn should_keep_planner_statistics_as_well_as_time_series_reads_after_copy() {
    // Arrange
    let cassie = limited_cassie(2);

    // Act
    let (rows, total) = run(async {
        let mut session = session_with_table(&cassie, &[TIME_INDEX]).await;
        copy_batch(&mut session, 0).await;
        wait_for_statistics(&cassie, BATCH as u64).await;
        copy_batch(&mut session, BATCH).await;
        let total = wire::data_rows(&session.run(TOTAL).await);
        let table = crate::support_sql::canonical_test_collection(&cassie, "loaded");
        let stats = cassie.catalog.get_cardinality_stats(&table);
        (stats.map(|stats| stats.row_count), total)
    });

    // Assert
    assert_eq!(rows, Some(400), "rows that the planner knows of");
    assert_eq!(total, [[Some("400".to_owned()), Some("400".to_owned())]]);
}

/// Refs #2048.
#[test]
fn should_read_copied_time_series_rows_after_a_restart() {
    // Arrange
    let path = wire::data_dir("issue-copy-time-series");
    let open = || {
        let config = crate::support_sql::with_test_root_password(
            cassie::config::CassieRuntimeConfig::default(),
        );
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("local storage");
        cassie.startup().expect("startup");
        cassie
    };
    run(async {
        let cassie = open();
        let mut session = session_with_table(&cassie, &[TIME_INDEX]).await;
        copy_batch(&mut session, 0).await;
    });

    // Act
    let restarted = open();
    let reader = restarted.create_session("root", None);
    let total = restarted
        .execute_sql(&reader, TOTAL, vec![])
        .expect("read after the restart")
        .rows()
        .to_vec();

    // Assert
    let loaded = cassie::types::Value::Int64(200);
    assert_eq!(total, [vec![loaded.clone(), loaded]]);
}

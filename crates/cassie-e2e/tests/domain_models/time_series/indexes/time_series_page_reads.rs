//! Refs #1350. A page in time order reads the start of its range, not all of it.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use super::support_sql as support;

/// Rows of one device on one day.
const ROWS: usize = 3_000;

/// `events` has the index, `plain` has the same rows without one. Six rows
/// share each second, and their ids fall while the time rises. The second
/// device has one of the first five rows.
fn fixture() -> (Cassie, CassieSession) {
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for table in ["events", "plain"] {
        let create = format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, device TEXT NOT NULL, at TIMESTAMP NOT \
             NULL, amount INT)"
        );
        let fill = format!(
            "INSERT INTO {table} SELECT {ROWS} - n, CASE WHEN n % 10 = 3 THEN 'd2' ELSE 'd1' \
             END, TIMESTAMP '2026-01-14 00:00:00' + (n / 6) * INTERVAL '1 second', n % 50 FROM \
             generate_series(0, {}) AS s(n)",
            ROWS - 1
        );
        for statement in [create, fill] {
            run(&cassie, &session, &statement);
        }
    }
    run(
        &cassie,
        &session,
        "CREATE INDEX events_at ON events USING time_series (at) WITH (bucket_width = '1 day', \
         partition_by = device)",
    );
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn fetched(cassie: &Cassie) -> u64 {
    cassie.metrics()["time_series"]["row_point_fetches"]
        .as_u64()
        .expect("fetched rows")
}

/// The rest of each query, whether its answer equals that of the plain table,
/// and the rows that it fetched.
fn read(rests: &[&'static str]) -> Vec<(&'static str, bool, u64)> {
    let (cassie, session) = fixture();
    rests
        .iter()
        .map(|rest| {
            let query = |table: &str| rest.replacen("FROM t", &format!("FROM {table}"), 1);
            let before = fetched(&cassie);
            let rows = run(&cassie, &session, &query("events"));
            let fetches = fetched(&cassie) - before;
            (
                *rest,
                rows == run(&cassie, &session, &query("plain")),
                fetches,
            )
        })
        .collect()
}

#[test]
fn should_fetch_only_the_start_of_a_range_for_a_page_in_time_order() {
    // Arrange
    let pages = [
        "SELECT id, at FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id LIMIT 10",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id DESC LIMIT 7",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id LIMIT 128",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, amount DESC, id \
         LIMIT 3 OFFSET 40",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' AND amount > 25 ORDER BY at, \
         id LIMIT 20",
        "SELECT id FROM t WHERE device = 'd1' AND at < '2026-01-14 00:00:05' ORDER BY at, id \
         LIMIT 100",
    ];

    // Act
    let observed = read(&pages);

    // Assert
    for (page, equal, fetches) in observed {
        assert!(equal, "{page}");
        assert!(fetches <= 140, "{fetches} rows fetched for {page}");
    }
}

#[test]
fn should_split_equal_timestamps_across_pages_as_a_full_sort_does() {
    // Arrange
    let (cassie, session) = fixture();
    let page = |table: &str, id_order: &str, limit: usize, offset: usize| {
        format!(
            "SELECT id FROM {table} WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id \
             {id_order} LIMIT {limit} OFFSET {offset}"
        )
    };

    // Act
    let differences = (120..=136)
        .flat_map(|limit| [("ASC", limit, 0), ("DESC", limit, 0), ("DESC", 5, limit)])
        .filter(|(id_order, limit, offset)| {
            let answer =
                |table: &str| run(&cassie, &session, &page(table, id_order, *limit, *offset));
            answer("events") != answer("plain")
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(differences, []);
}

#[test]
fn should_widen_the_read_until_a_page_is_full() {
    // Arrange
    let pages = [
        // Few rows match, and they lie apart.
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' AND amount = 7 ORDER BY at, \
         id LIMIT 9",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' AND amount = 7 ORDER BY at, \
         id LIMIT 500",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' AND amount = 99 ORDER BY at \
         LIMIT 1",
        // The range starts late in its bucket.
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14 00:07:00' ORDER BY at, id \
         LIMIT 5",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id LIMIT 5 \
         OFFSET 2690",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-15' ORDER BY at, id LIMIT 5",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id LIMIT 0",
    ];

    // Act
    let observed = read(&pages);

    // Assert
    for (page, equal, _) in observed {
        assert!(equal, "{page}");
    }
}

#[test]
fn should_read_the_whole_range_when_the_page_is_not_in_time_order() {
    // Arrange
    let pages = [
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at DESC, id LIMIT 5",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY amount, at, id LIMIT 5",
        "SELECT id, amount AS at FROM t WHERE device = 'd1' AND at >= '2026-01-14' ORDER BY at, id \
         LIMIT 5",
        "SELECT id FROM t WHERE at >= '2026-01-14' ORDER BY at, id LIMIT 5",
        // The index takes no bound from a date, so one scan reads both partitions, one after the other.
        "SELECT id FROM t WHERE at >= DATE '2026-01-14' ORDER BY at, id LIMIT 5",
    ];

    // Act
    let observed = read(&pages);

    // Assert
    for (page, equal, fetches) in observed {
        assert!(equal, "{page}");
        // The shadowed name keeps the query off the index.
        assert!(
            fetches == 0 || fetches >= 2_700,
            "{fetches} rows fetched for {page}"
        );
    }
}

/// The short reads cost little next to the range that they do not decide.
#[test]
fn should_bound_the_rows_fetched_for_a_page_that_never_fills() {
    // Arrange
    let pages = [
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' AND amount < 0 ORDER BY at, \
         id LIMIT 10",
        "SELECT id FROM t WHERE device = 'd1' AND at >= '2026-01-14' AND amount < 0 ORDER BY at, \
         id LIMIT 300",
        "SELECT id FROM t WHERE device = 'd2' AND at >= '2026-01-14' AND amount < 0 ORDER BY at, \
         id LIMIT 10",
    ];

    // Act
    let observed = read(&pages);

    // Assert
    for ((page, equal, fetches), rows) in observed.into_iter().zip([2_700, 2_700, 300]) {
        assert!(equal, "{page}");
        assert!(fetches <= rows * 4 / 3, "{fetches} rows fetched for {page}");
    }
}

/// A group of equal timestamps that is most of the range is not read twice.
#[test]
fn should_fetch_a_large_group_of_equal_timestamps_once() {
    // Arrange
    let (cassie, session) = fixture();
    run(
        &cassie,
        &session,
        "INSERT INTO events SELECT 10000 + n, 'd3', TIMESTAMP '2026-01-14 00:00:00' + \
         GREATEST(n - 2000, 0) * INTERVAL '1 second', n FROM generate_series(0, 2399) AS s(n)",
    );
    let before = fetched(&cassie);

    // Act
    let rows = run(
        &cassie,
        &session,
        "SELECT id FROM events WHERE device = 'd3' AND at >= '2026-01-14' AND amount > 2100 \
         ORDER BY at, id LIMIT 2",
    );

    // Assert
    assert_eq!(rows, [[Value::Int64(12_101)], [Value::Int64(12_102)]]);
    assert_eq!(fetched(&cassie) - before, 2_400);
}

/// Each storage scan opens the files of its range again, so a read of a table
/// with many files costs as much as the scans it makes.
#[test]
fn should_open_one_scan_for_a_page_of_one_partition() {
    // Arrange
    let (cassie, session) = fixture();
    let page = "SELECT id FROM events WHERE device = 'd1' AND at >= '2026-01-14' AND at < \
                '2026-01-16' ORDER BY at, id LIMIT 128";
    let before = cassie.midge.query_scans_opened_for_diagnostics();

    // Act
    let rows = run(&cassie, &session, page);

    // Assert
    let scans = cassie.midge.query_scans_opened_for_diagnostics() - before;
    assert_eq!((rows.len(), scans), (128, 1));
}

/// The counts of a few buckets are looked up by their starts.
#[test]
fn should_find_the_rows_of_every_bucket_in_a_short_range() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for table in ["events", "plain"] {
        for sql in [
            format!("CREATE TABLE {table} (id INT PRIMARY KEY, device TEXT, at TIMESTAMP)"),
            format!(
                "INSERT INTO {table} SELECT n, CASE WHEN n % 3 = 0 THEN 'd2' ELSE 'd1' END, \
                 TIMESTAMP '1969-12-28 00:30:00' + n * INTERVAL '47 minutes' FROM \
                 generate_series(0, 299) AS s(n) WHERE n % 50 > 9"
            ),
            format!(
                "INSERT INTO {table} VALUES (900, 'd1', '-infinity'), (901, 'd1', 'infinity'), \
                 (902, NULL, '1970-01-01 02:00:00')"
            ),
        ] {
            run(&cassie, &session, &sql);
        }
    }
    run(
        &cassie,
        &session,
        "CREATE INDEX events_at ON events USING time_series (at) WITH (bucket_width = '5 hours', \
         partition_by = device)",
    );
    let bounds = [
        "'1969-12-30 01:00:00'",
        "'1969-12-31 23:59:59.5'",
        "'1970-01-01'",
        "'1970-01-01 05:00:00'",
        "'1970-01-02 10:00:00'",
        "'1970-03-01'",
        "'-infinity'",
        "'infinity'",
    ];
    let mut differing = Vec::new();

    // Act
    for lower in bounds {
        for upper in bounds {
            for (least, most) in [(">=", "<"), (">", "<=")] {
                let rest = format!(
                    "WHERE device = 'd1' AND at {least} {lower} AND at {most} {upper} ORDER BY at, id"
                );
                let read =
                    |table| run(&cassie, &session, &format!("SELECT id FROM {table} {rest}"));
                if read("events") != read("plain") {
                    differing.push(rest);
                }
            }
        }
    }

    // Assert
    let fallbacks = cassie.metrics()["time_series"]["fallback_scans"].as_u64();
    assert_eq!((differing, fallbacks), (Vec::<String>::new(), Some(0)));
}

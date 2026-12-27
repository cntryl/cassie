//! Reads whose cost should follow what they return and not what is stored.

use std::time::Instant;

use crate::support_sql_fixture::{sql_fixture, sql_fixture_with_config, SqlFixture};
use cassie::config::{CassieRuntimeConfig, CassieRuntimeLimits, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;

const RANKED: &str = "SELECT id, search_score(body, 'fox') AS s FROM d \
     WHERE search(body, 'fox') ORDER BY s DESC LIMIT 3";
/// Holds three results and the postings in flight, not the statistics of 1,000 documents.
const SEARCH_BUDGET: usize = 2 * 1024 * 1024;

/// A table of `documents` documents of 100 words that all hold the word `fox`.
fn common_term(documents: u32) -> SqlFixture {
    let fixture = sql_fixture(
        "common-term",
        &["CREATE TABLE d (id INT PRIMARY KEY, body TEXT)"],
    );
    let words = (0..100)
        .map(|word| format!("w{word}"))
        .collect::<Vec<_>>()
        .join(" ");
    let ids = (0..documents).collect::<Vec<_>>();
    for batch in ids.chunks(50) {
        let rows = batch
            .iter()
            .map(|id| format!("({id}, 'fox {words}')"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = fixture.rows(&format!("INSERT INTO d VALUES {rows}"));
    }
    let _ = fixture.rows("CREATE INDEX d_body ON d USING fulltext (body)");
    fixture
}

/// The ranked read of `fixture` under [`SEARCH_BUDGET`].
fn ranked_within_budget(fixture: &SqlFixture) -> Result<Vec<Vec<Value>>, String> {
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: SEARCH_BUDGET,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    fixture
        .cassie
        .execute_sql_with_controls(
            &fixture.session,
            RANKED,
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        )
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

/// Refs #2046.
#[test]
fn should_rank_a_common_term_within_memory_that_does_not_grow_with_its_matches() {
    // Arrange
    let few = common_term(10);
    let many = common_term(1_000);
    let expected = many.rows(RANKED);

    // Act
    let outcomes = [ranked_within_budget(&few), ranked_within_budget(&many)];

    // Assert
    assert!(outcomes[0].is_ok(), "10 matches: {:?}", outcomes[0]);
    assert_eq!(outcomes[1], Ok(expected), "1,000 matches");
}

/// Storage entries and native bucket reads of one hour of the partition `a`.
fn one_hour(fixture: &SqlFixture) -> (u64, u64) {
    let hits = || {
        fixture.cassie.metrics()["time_series"]["bucket_native_hits"]
            .as_u64()
            .unwrap_or_default()
    };
    let (entries, before) = (
        fixture.cassie.midge.query_scan_entries_for_diagnostics(),
        hits(),
    );
    let rows = fixture.rows(
        "SELECT id FROM e WHERE tenant = 'a' AND ts >= '2026-01-01T00:00:00Z' AND ts < \
         '2026-01-01T01:00:00Z' ORDER BY ts, id LIMIT 10",
    );
    assert_eq!(rows, [[Value::Int64(0)]]);
    (
        fixture.cassie.midge.query_scan_entries_for_diagnostics() - entries,
        hits() - before,
    )
}

/// Refs #2079.
#[test]
fn should_read_the_same_entries_for_one_hour_when_other_buckets_are_added() {
    // Arrange
    let fixture = sql_fixture(
        "bucket-counts",
        &[
            "CREATE TABLE e (id INT PRIMARY KEY, tenant TEXT, ts TIMESTAMP)",
            "CREATE INDEX e_ts ON e USING time_series (ts) WITH (bucket_width = '1 hour', \
             partition_by = tenant)",
            "INSERT INTO e VALUES (0, 'a', '2026-01-01T00:00:00Z')",
        ],
    );
    let alone = one_hour(&fixture);
    let others = (0..100)
        .map(|id| {
            format!(
                "({}, 'b', '2026-02-{:02}T{:02}:00:00Z')",
                id + 1,
                id / 24 + 1,
                id % 24
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let _ = fixture.rows(&format!("INSERT INTO e VALUES {others}"));

    // Act
    let beside_others = one_hour(&fixture);

    // Assert
    assert_eq!(alone.1, 1, "the read uses the buckets of the index");
    assert_eq!(beside_others, alone);
}

/// Refs #2079. Without a partition, the read goes from one to the next.
#[test]
fn should_leave_out_the_history_of_every_partition_when_one_hour_is_read() {
    // Arrange
    let fixture = sql_fixture(
        "bucket-counts-of-all-partitions",
        &[
            "CREATE TABLE e (id INT PRIMARY KEY, tenant TEXT, ts TIMESTAMP)",
            "CREATE INDEX e_ts ON e USING time_series (ts) WITH (bucket_width = '1 hour', \
             partition_by = tenant)",
            "INSERT INTO e SELECT x, 't' || x, TIMESTAMP '2026-01-01 00:10:00' \
             FROM generate_series(1, 3) AS s(x)",
        ],
    );
    let query = "SELECT id FROM e WHERE ts >= '2026-01-01T00:00:00Z' \
                 AND ts < '2026-01-01T01:00:00Z' ORDER BY id";
    let read = || {
        let scanned = || fixture.cassie.midge.query_scan_entries_for_diagnostics();
        let before = scanned();
        let rows = fixture.rows(query);
        (rows, scanned() - before)
    };
    let alone = read();
    let _ = fixture.rows(
        "INSERT INTO e SELECT 100 + x, 't' || (x % 3 + 1), \
         TIMESTAMP '2025-06-01 00:00:00' + x * INTERVAL '1 hour' \
         FROM generate_series(1, 150) AS s(x)",
    );
    let _ = fixture.rows(
        "INSERT INTO e SELECT 300 + x, 't' || (x % 3 + 1), \
         TIMESTAMP '2026-02-01 00:00:00' + x * INTERVAL '1 hour' \
         FROM generate_series(1, 150) AS s(x)",
    );

    // Act
    let beside_history = read();

    // Assert
    let expected = [1, 2, 3].map(|id| vec![Value::Int64(id)]);
    assert_eq!(alone.0, expected);
    assert_eq!(beside_history.0, expected);
    assert!(
        beside_history.1 <= alone.1 + 3,
        "one bucket of each partition more at most: {} entries, {} without history",
        beside_history.1,
        alone.1
    );
}

/// Refs #2097.
#[test]
fn should_not_read_an_unchanged_dimension_table_for_a_second_star_join() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let facts = (0..100)
        .map(|id| format!("({id}, {}, 1)", id % 10))
        .collect::<Vec<_>>()
        .join(", ");
    let dimension = (0..10)
        .map(|id| format!("({id}, 'n{id}')"))
        .collect::<Vec<_>>()
        .join(", ");
    let fixture = sql_fixture_with_config(
        "dimension-reuse",
        &[
            "CREATE TABLE d (id INT PRIMARY KEY, name TEXT)",
            "CREATE TABLE f (id INT PRIMARY KEY, d_id INT, amount INT)",
            &format!("INSERT INTO d VALUES {dimension}"),
            &format!("INSERT INTO f VALUES {facts}"),
        ],
        config,
    );
    let read = || {
        let rows_read = || {
            fixture.cassie.metrics()["read_paths"]["collection_scan_rows"]
                .as_u64()
                .expect("rows read")
        };
        let before = rows_read();
        let rows = fixture.rows(
            "SELECT d.name, sum(f.amount) FROM f JOIN d ON f.d_id = d.id GROUP BY d.name \
             ORDER BY d.name",
        );
        (rows, rows_read() - before)
    };
    let (first_rows, first) = read();

    // Act
    let (second_rows, second) = read();

    // Assert
    assert_eq!(second_rows, first_rows);
    assert!(first >= 110, "the first join reads both tables: {first}");
    assert!(
        second + 10 <= first,
        "the second join read {second} rows, the first {first}"
    );
}

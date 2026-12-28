//! Reads whose cost should follow what they return and not what is stored.

use std::num::NonZeroUsize;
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

const STAR: &str = "SELECT d.name, sum(f.amount) FROM f JOIN d ON f.d_id = d.id \
    GROUP BY d.name ORDER BY d.name";

fn star_fixture(budget: usize) -> SqlFixture {
    star_fixture_with_limit(budget, CassieRuntimeLimits::default().lane_cache_max_bytes)
}

fn star_fixture_with_limit(budget: usize, lane_limit: usize) -> SqlFixture {
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(budget);
    config.limits.lane_cache_max_bytes = lane_limit;
    let facts = (0..100)
        .map(|id| format!("({id}, {}, 1)", id % 10))
        .collect::<Vec<_>>()
        .join(", ");
    let dimension = (0..10)
        .map(|id| format!("({id}, 'n{id}')"))
        .collect::<Vec<_>>()
        .join(", ");
    sql_fixture_with_config(
        "dimension-reuse",
        &[
            "CREATE TABLE d (id INT PRIMARY KEY, name TEXT)",
            "CREATE TABLE f (id INT PRIMARY KEY, d_id INT, amount INT)",
            &format!("INSERT INTO d VALUES {dimension}"),
            &format!("INSERT INTO f VALUES {facts}"),
        ],
        config,
    )
}

fn star_read(fixture: &SqlFixture, sql: &str) -> (Vec<Vec<Value>>, u64, u64) {
    let counts = || {
        let metrics = fixture.cassie.metrics();
        (
            metrics["read_paths"]["collection_scan_rows"]
                .as_u64()
                .expect("rows read"),
            metrics["finished_inputs"]["dimension_rows"]
                .as_u64()
                .expect("dimension rows"),
        )
    };
    let before = counts();
    let rows = fixture.rows(sql);
    let after = counts();
    (rows, after.0 - before.0, after.1 - before.1)
}

/// Refs #2097.
#[test]
fn should_not_read_an_unchanged_dimension_table_for_a_second_star_join() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let (first_rows, first, first_dimension) = star_read(&fixture, STAR);

    // Act
    let (second_rows, second, second_dimension) = star_read(&fixture, STAR);

    // Assert
    assert_eq!(second_rows, first_rows);
    assert!(first >= 110, "the first join reads both tables: {first}");
    assert!(
        second + 10 <= first,
        "the second join read {second} rows, the first {first}"
    );
    assert_eq!((first_dimension, second_dimension), (10, 0));
    assert_eq!(
        fixture.cassie.metrics()["finished_inputs"]["max_bytes"],
        8 * 1024 * 1024
    );
}

/// Refs #2097.
#[test]
fn should_reuse_a_dimension_when_only_the_fact_has_an_alias() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let original = star_read(&fixture, STAR);

    // Act
    let renamed = star_read(
        &fixture,
        "SELECT d.name, sum(s.amount) FROM f AS s JOIN d ON s.d_id = d.id \
         GROUP BY d.name ORDER BY d.name",
    );

    // Assert
    assert_eq!(renamed.0, original.0);
    assert_eq!(renamed.2, 0);
    assert_eq!(renamed.1, 100);
}

/// Refs #2097.
#[test]
fn should_read_the_dimension_each_time_without_a_shared_pool() {
    // Arrange
    let fixture = star_fixture(0);
    let first = star_read(&fixture, STAR);

    // Act
    let second = star_read(&fixture, STAR);

    // Assert
    assert_eq!(first, second);
    assert_eq!((second.1, second.2), (110, 10));
    assert_eq!(
        fixture.cassie.metrics()["finished_inputs"]["retained_bytes"],
        0
    );
}

/// Refs #2097.
#[test]
fn should_apply_the_current_predicate_to_an_unfiltered_dimension() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let filtered = |name: &str| {
        format!(
            "SELECT d.name, sum(f.amount) FROM f JOIN d ON f.d_id = d.id \
         WHERE d.name = '{name}' GROUP BY d.name"
        )
    };
    let first = star_read(&fixture, &filtered("n1"));
    fixture
        .execute("UPDATE f SET amount = 2 WHERE d_id = 2")
        .unwrap();

    // Act
    let second = star_read(&fixture, &filtered("n2"));
    fixture
        .execute("UPDATE d SET name = 'new' WHERE id = 2")
        .unwrap();
    let changed = star_read(&fixture, &filtered("new"));

    // Assert
    assert_eq!(first.0, [vec![Value::from("n1"), Value::Int64(10)]]);
    assert_eq!(
        second,
        (vec![vec![Value::from("n2"), Value::Int64(20)]], 100, 0)
    );
    assert_eq!(
        changed,
        (vec![vec![Value::from("new"), Value::Int64(20)]], 110, 10)
    );
}

/// Refs #2097.
/// Refs #1875.
#[test]
fn should_keep_staged_dimension_values_private_until_rollback() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let original = fixture.rows(STAR);
    let warm = fixture.cassie.metrics();
    fixture.execute("BEGIN").unwrap();
    fixture
        .execute("UPDATE d SET name = 'private' WHERE id = 0")
        .unwrap();

    // Act
    let staged = fixture.rows(STAR);
    let during = fixture.cassie.metrics();
    fixture.execute("ROLLBACK").unwrap();
    let restored = fixture.rows(STAR);
    let after = fixture.cassie.metrics();

    // Assert
    assert!(staged.contains(&vec![Value::from("private"), Value::Int64(10)]));
    assert_eq!(restored, original);
    let before = &warm["finished_inputs"];
    let staged_inputs = &during["finished_inputs"];
    let restored_inputs = &after["finished_inputs"];
    assert!(before["retained_bytes"].as_u64().unwrap() > 0);
    for key in ["retained_bytes", "misses", "evictions"] {
        assert_eq!(staged_inputs[key], before[key]);
        assert_eq!(restored_inputs[key], before[key]);
    }
    assert_eq!(staged_inputs["hits"], before["hits"]);
    assert_eq!(
        restored_inputs["hits"].as_u64().unwrap(),
        before["hits"].as_u64().unwrap() + 1
    );
}

/// Refs #2097.
#[test]
fn should_leave_an_older_snapshot_on_its_original_dimension() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let writer = fixture.cassie.create_session("tester", None);
    fixture
        .execute("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .unwrap();
    let original = fixture.rows(STAR);
    fixture
        .cassie
        .execute_sql(&writer, "UPDATE d SET name = 'fresh' WHERE id = 0", vec![])
        .unwrap();

    // Act
    let fresh = fixture.cassie.execute_sql(&writer, STAR, vec![]).unwrap();
    let pinned = fixture.rows(STAR);
    fixture.execute("COMMIT").unwrap();

    // Assert
    assert!(fresh
        .rows()
        .contains(&vec![Value::from("fresh"), Value::Int64(10)]));
    assert_eq!(pinned, original);
}

/// Refs #2097.
#[test]
fn should_reload_a_dimension_after_a_schema_change() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let original = fixture.rows(STAR);
    fixture
        .execute("ALTER TABLE d ADD COLUMN note TEXT")
        .unwrap();

    // Act
    let changed = star_read(&fixture, STAR);

    // Assert
    assert_eq!(changed.0, original);
    assert_eq!(changed.2, 10);
}

/// Refs #2097.
#[test]
fn should_recheck_grants_on_a_cached_dimension() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    fixture.cassie.startup().expect("start role catalog");
    for sql in [
        "CREATE ROLE reader LOGIN PASSWORD 'reader-secret'",
        "GRANT USAGE ON SCHEMA public TO reader",
        "GRANT SELECT ON TABLE public.f TO reader",
        "GRANT SELECT ON TABLE public.d TO reader",
    ] {
        fixture.execute_as_root(sql).unwrap();
    }
    let reader = fixture
        .cassie
        .authenticate_role("reader", Some("reader-secret"), None)
        .unwrap();
    let read = || fixture.cassie.execute_sql(&reader, STAR, vec![]);
    assert!(read().is_ok());
    assert!(
        fixture.cassie.metrics()["finished_inputs"]["retained_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    fixture
        .execute_as_root("REVOKE SELECT ON TABLE public.d FROM reader")
        .unwrap();

    // Act
    let denied = read();

    // Assert
    assert!(matches!(
        denied,
        Err(cassie_runtime::CassieError::InsufficientPrivilege)
    ));
}

/// Refs #2097.
#[test]
fn should_scan_a_dimension_that_exceeds_the_finished_input_cap() {
    // Arrange
    let fixture = star_fixture_with_limit(64 * 1024 * 1024, 128);
    let first = star_read(&fixture, STAR);

    // Act
    let second = star_read(&fixture, STAR);

    // Assert
    assert_eq!(second, first);
    assert_eq!(second.2, 10);
    assert_eq!(
        fixture.cassie.metrics()["finished_inputs"]["retained_bytes"],
        0
    );
}

/// Refs #1875.
#[test]
fn should_reuse_finished_dimension_bytes_without_a_duplicate_lane_fill() {
    // Arrange
    let fixture = star_fixture(64 * 1024 * 1024);
    let before = fixture.cassie.metrics();
    let first = star_read(&fixture, STAR);
    let initial = fixture.cassie.metrics();
    let second = star_read(&fixture, STAR);
    let warmed = fixture.cassie.metrics();

    // Act
    let third = star_read(&fixture, STAR);
    let after = fixture.cassie.metrics();

    // Assert
    assert_eq!(first.0, second.0);
    assert_eq!(second.0, third.0);
    assert_eq!((first.2, second.2, third.2), (10, 0, 0));
    let fills =
        |metrics: &serde_json::Value| metrics["storage"]["lane_cache"]["fills"].as_u64().unwrap();
    assert_eq!(fills(&initial), fills(&before));
    assert_eq!(
        fills(&warmed),
        fills(&initial) + 1,
        "only the fact scan fills lanes"
    );
    let resident = &initial["finished_inputs"]["retained_bytes"];
    assert!(resident.as_u64().unwrap() > 0);
    assert_eq!(warmed["finished_inputs"]["retained_bytes"], *resident);
    assert_eq!(after["finished_inputs"]["retained_bytes"], *resident);
    assert_eq!(
        after["finished_inputs"]["hits"].as_u64().unwrap(),
        initial["finished_inputs"]["hits"].as_u64().unwrap() + 2
    );
    assert_eq!(
        after["storage"]["lane_cache"]["fills"],
        warmed["storage"]["lane_cache"]["fills"]
    );
}

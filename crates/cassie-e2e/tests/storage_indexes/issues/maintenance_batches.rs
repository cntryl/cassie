//! How much a write and a retention command redo of what they did not change.

use crate::support_sql::canonical_test_collection;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie_runtime::QueryResult;
use serde_json::json;

/// Rows of the rollup query, read from the rollup or, with `filter`, from the table.
fn totals(fixture: &SqlFixture, keys: &str, filter: &str) -> Vec<Vec<cassie::types::Value>> {
    fixture.rows(&format!(
        "SELECT {keys}, COUNT(*) AS total, SUM(amount) AS amounts FROM ev {filter} \
         GROUP BY time_bucket('1 hour', at), {keys} \
         ORDER BY time_bucket('1 hour', at), {keys}"
    ))
}

fn hourly_fixture(keys: &str, seed: &str) -> SqlFixture {
    let index = format!(
        "CREATE INDEX ev_at ON ev USING time_series (at) WITH (bucket_width = '1 hour', \
         partition_by = '{}')",
        keys.replace(' ', "")
    );
    let rollup = format!(
        "CREATE ROLLUP r ON ev USING time_bucket('1 hour', at) GROUP BY {keys} \
         AGGREGATES COUNT(*) AS total, SUM(amount) AS amounts"
    );
    sql_fixture(
        "hourly-rollup",
        &[
            "CREATE TABLE ev (id INT PRIMARY KEY, g TEXT NOT NULL, h TEXT NOT NULL, \
             at TIMESTAMP NOT NULL, amount INT)",
            &index,
            seed,
            &rollup,
            "REFRESH ROLLUP r",
        ],
    )
}

fn rollup_counter(fixture: &SqlFixture, name: &str) -> u64 {
    fixture.cassie.metrics()["rollups"][name]
        .as_u64()
        .expect("rollup counter")
}

/// Writes rows to a table with an hourly rollup over `keys` and checks what
/// the insert, move and delete recomputed.
fn assert_incremental_insert(keys: &str) {
    // Arrange
    let fixture = hourly_fixture(
        keys,
        "INSERT INTO ev VALUES (1, 'a', 'x', '2026-01-01T00:10:00Z', 1), \
         (2, 'a', 'x', '2026-01-01T01:10:00Z', 2), (3, 'b', 'y', '2026-01-01T02:10:00Z', 3)",
    );
    let counter = |name: &str| rollup_counter(&fixture, name);
    let refreshes = counter("refreshes");
    let groups = counter("incremental_groups_recomputed");

    // Act
    let _ = fixture.rows("INSERT INTO ev VALUES (4, 'a', 'x', '2026-01-01T00:20:00Z', 4)");
    let refreshes = counter("refreshes") - refreshes;
    let groups_after_insert = counter("incremental_groups_recomputed");
    let _ = fixture.rows("UPDATE ev SET amount = 20, at = '2026-01-01T00:30:00Z' WHERE id = 2");
    let groups_after_move = counter("incremental_groups_recomputed");
    let _ = fixture.rows("DELETE FROM ev WHERE id = 3");
    let groups_after_delete = counter("incremental_groups_recomputed");
    let rewrites = counter("rewrite_hits");
    let incremental = totals(&fixture, keys, "");
    let used_rollup = counter("rewrite_hits") == rewrites + 1;
    let authoritative = totals(&fixture, keys, "WHERE id >= 0");
    let _ = fixture.rows("REFRESH ROLLUP r");

    // Assert
    assert_eq!(
        groups_after_insert - groups,
        1,
        "single inserted group over {keys}"
    );
    assert_eq!(
        refreshes, 1,
        "the incremental publication must be the only refresh over {keys}"
    );
    assert_eq!(groups_after_move - groups_after_insert, 2);
    assert_eq!(groups_after_delete - groups_after_move, 1);
    assert!(
        used_rollup,
        "the incrementally maintained result must be usable"
    );
    assert_eq!(incremental, authoritative);
    assert_eq!(incremental, totals(&fixture, keys, ""));
}

/// Refs #2052.
#[test]
fn should_recompute_one_hourly_bucket_after_a_one_row_insert() {
    assert_incremental_insert("g");
}

/// Refs #2052.
#[test]
fn should_recompute_one_bucket_of_two_keys_after_a_one_row_insert() {
    assert_incremental_insert("g, h");
}

/// Refs #2052.
#[test]
fn should_keep_colliding_partition_tuples_in_distinct_hourly_rollup_groups() {
    // Arrange
    let fixture = hourly_fixture(
        "g, h",
        "INSERT INTO ev VALUES (1, 'a\u{1f}b', 'c', '2026-01-01T00:10:00Z', 100), \
         (2, 'a', 'b\u{1f}c', '2026-01-01T00:10:00Z', 200)",
    );
    let groups = rollup_counter(&fixture, "incremental_groups_recomputed");
    let rewrites = rollup_counter(&fixture, "rewrite_hits");

    // Act
    let _ = fixture.rows("INSERT INTO ev VALUES (3, 'a\u{1f}b', 'c', '2026-01-01T00:20:00Z', 1)");
    let derived = totals(&fixture, "g, h", "");
    let used_rollup = rollup_counter(&fixture, "rewrite_hits") == rewrites + 1;
    let source = totals(&fixture, "g, h", "WHERE id >= 0");

    // Assert
    assert_eq!(
        rollup_counter(&fixture, "incremental_groups_recomputed") - groups,
        1
    );
    assert_eq!(derived.len(), 2);
    assert!(used_rollup);
    assert_eq!(derived, source);
}

/// Refs #2052.
#[test]
fn should_read_the_same_hourly_bucket_when_unrelated_buckets_exist() {
    // Arrange
    let thin = "INSERT INTO ev VALUES (1, 'a', 'x', '2026-01-01T00:10:00Z', 1)";
    let wide = "INSERT INTO ev VALUES (1, 'a', 'x', '2026-01-01T00:10:00Z', 1), \
                (2, 'a', 'x', '2026-01-01T01:10:00Z', 2), (3, 'b', 'y', '2026-01-01T00:10:00Z', 3)";
    let entries = |fixture: &SqlFixture| {
        let reads = || fixture.cassie.midge.query_scan_entries_for_diagnostics();
        let before = reads();
        let groups = rollup_counter(fixture, "incremental_groups_recomputed");
        let _ = fixture.rows("INSERT INTO ev VALUES (4, 'a', 'x', '2026-01-01T00:20:00Z', 4)");
        (
            reads() - before,
            rollup_counter(fixture, "incremental_groups_recomputed") - groups,
        )
    };
    let rollup_entries = |seed| {
        let active = hourly_fixture("g, h", seed);
        // The general scan counter includes source work from the INSERT.
        let control = hourly_fixture("g, h", seed);
        let _ = control.rows("DROP ROLLUP r");
        let (active_reads, groups) = entries(&active);
        let (ordinary_reads, control_groups) = entries(&control);
        assert_eq!(control_groups, 0);
        (active_reads.checked_sub(ordinary_reads).unwrap(), groups)
    };

    // Act
    let (thin_reads, thin_groups) = rollup_entries(thin);
    let (wide_reads, wide_groups) = rollup_entries(wide);

    // Assert
    assert!(thin_reads > 0, "the updated bucket must be read");
    assert_eq!(thin_reads, wide_reads);
    assert_eq!((thin_groups, wide_groups), (1, 1));
}

/// Refs #2053. Each commit of the table advances its generation by one.
#[test]
fn should_delete_expired_rows_in_batches_when_retention_is_enforced_by_command() {
    // Arrange
    let fixture = sql_fixture(
        "retention-command-batches",
        &[
            "CREATE TABLE events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
            "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
        ],
    );
    let collection = canonical_test_collection(&fixture.cassie, "events");
    let rows = (0..600)
        .map(|id| {
            let row = json!({"id": id, "event_at": "2026-01-01T12:00:00Z"});
            (Some(format!("row-{id:03}")), row)
        })
        .collect();
    fixture
        .cassie
        .midge
        .put_documents(&collection, rows)
        .expect("store expired rows");
    let generation = || {
        fixture
            .cassie
            .midge
            .collection_generation(&collection)
            .expect("generation")
    };
    let before = generation();

    // Act
    let enforced = fixture.execute("ENFORCE RETENTION POLICY keep AT '2026-01-10T00:00:00Z'");

    // Assert
    assert_eq!(
        enforced.as_ref().map(QueryResult::command).ok(),
        Some("ENFORCE RETENTION 600")
    );
    let commits = generation() - before;
    assert!(commits <= 3, "600 rows took {commits} commits");
}

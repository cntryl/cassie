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

/// Writes rows to a table with an hourly rollup over `keys` and checks what
/// the first insert recomputed.
fn assert_incremental_insert(keys: &str) {
    // Arrange
    let index = format!(
        "CREATE INDEX ev_at ON ev USING time_series (at) WITH (bucket_width = '1 hour', \
         partition_by = '{}')",
        keys.replace(' ', "")
    );
    let rollup = format!(
        "CREATE ROLLUP r ON ev USING time_bucket('1 hour', at) GROUP BY {keys} \
         AGGREGATES COUNT(*) AS total, SUM(amount) AS amounts"
    );
    let fixture = sql_fixture(
        "hourly-rollup",
        &[
            "CREATE TABLE ev (id INT PRIMARY KEY, g TEXT NOT NULL, h TEXT NOT NULL, \
             at TIMESTAMP NOT NULL, amount INT)",
            &index,
            "INSERT INTO ev VALUES (1, 'a', 'x', '2026-01-01T00:10:00Z', 1), \
             (2, 'a', 'x', '2026-01-01T01:10:00Z', 2), (3, 'b', 'y', '2026-01-01T02:10:00Z', 3)",
            &rollup,
            "REFRESH ROLLUP r",
        ],
    );
    let counter = |name: &str| {
        fixture.cassie.metrics()["rollups"][name]
            .as_u64()
            .unwrap_or_default()
    };
    let refreshes = counter("refreshes");
    let groups = counter("incremental_groups_recomputed");

    // Act
    let _ = fixture.rows("INSERT INTO ev VALUES (4, 'a', 'x', '2026-01-01T00:20:00Z', 4)");
    let refreshes = counter("refreshes") - refreshes;
    let groups = counter("incremental_groups_recomputed") - groups;
    let _ = fixture.rows("UPDATE ev SET amount = 20, at = '2026-01-01T00:30:00Z' WHERE id = 2");
    let _ = fixture.rows("DELETE FROM ev WHERE id = 3");
    let incremental = totals(&fixture, keys, "");
    let authoritative = totals(&fixture, keys, "WHERE id >= 0");
    let _ = fixture.rows("REFRESH ROLLUP r");

    // Assert
    assert_eq!(groups, 1, "one row must recompute one group over {keys}");
    assert_eq!(
        refreshes, 1,
        "the incremental publication must be the only refresh over {keys}"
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

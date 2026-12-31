//! How much a write and a retention command redo of what they did not change.

use crate::support_sql::canonical_test_collection;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::app::{ProjectionReplayBatch, ProjectionReplayEvent};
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

fn assert_rollup_source_reads(fixture: &SqlFixture, expected: usize) {
    let metrics = fixture.cassie.metrics();
    let groups = metrics["rollups"]["last_incremental_groups"]
        .as_array()
        .expect("incremental group diagnostics");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["source_documents_read"], json!(expected));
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
    assert_rollup_source_reads(&fixture, 0);
}

/// Refs #2052.
#[test]
fn should_read_the_same_hourly_bucket_when_unrelated_buckets_exist() {
    // Arrange
    let thin = "INSERT INTO ev VALUES (1, 'a', 'x', '2026-01-01T00:10:00Z', 1)";
    let wide = "INSERT INTO ev VALUES (1, 'a', 'x', '2026-01-01T00:10:00Z', 1), \
                (2, 'a', 'x', '2026-01-01T01:10:00Z', 2), (3, 'b', 'y', '2026-01-01T00:10:00Z', 3)";
    for seed in [thin, wide] {
        let active = hourly_fixture("g, h", seed);
        let control = hourly_fixture("g, h", seed);
        let _ = control.rows("DROP ROLLUP r");
        let groups = rollup_counter(&active, "incremental_groups_recomputed");
        let insert = "INSERT INTO ev VALUES (4, 'a', 'x', '2026-01-01T00:20:00Z', 4)";

        // Act
        let _ = active.rows(insert);
        let _ = control.rows(insert);

        // Assert
        assert_eq!(
            rollup_counter(&active, "incremental_groups_recomputed") - groups,
            1
        );
        assert_rollup_source_reads(&active, 0);
        assert_eq!(rollup_counter(&control, "incremental_groups_recomputed"), 0);
        assert_eq!(totals(&active, "g, h", ""), totals(&control, "g, h", ""));
    }
}

fn daily_amounts(fixture: &SqlFixture, filter: &str) -> Vec<Vec<cassie::types::Value>> {
    fixture.rows(&format!(
        "SELECT g, COUNT(*) AS total, SUM(amount) AS amounts FROM ev {filter} \
         GROUP BY time_bucket('1 day', at), g ORDER BY time_bucket('1 day', at), g"
    ))
}

fn daily_nullable_fixture(rows: &str) -> SqlFixture {
    sql_fixture(
        "rollup-nullable-daily",
        &[
            "CREATE TABLE ev (id INT PRIMARY KEY, g TEXT NOT NULL, at TIMESTAMP NOT NULL, \
             amount INT)",
            "CREATE INDEX ev_at ON ev USING time_series (at) \
             WITH (bucket_width = '1 day', partition_by = g)",
            &format!("INSERT INTO ev VALUES {rows}"),
            "CREATE ROLLUP r ON ev USING time_bucket('1 day', at) GROUP BY g \
             AGGREGATES COUNT(*) AS total, SUM(amount) AS amounts",
        ],
    )
}

/// Replays successive payloads of one document in one batch.
fn replay(fixture: &SqlFixture, batch: &str, payloads: Vec<Option<serde_json::Value>>) {
    let events = payloads
        .into_iter()
        .enumerate()
        .map(|(position, payload)| ProjectionReplayEvent {
            event_id: format!("{batch}-{position}"),
            checkpoint: format!("{batch}-{position}"),
            position: None,
            document_id: "d".to_owned(),
            payload,
        })
        .collect();
    fixture
        .cassie
        .replay_projection_batch(ProjectionReplayBatch {
            projection: canonical_test_collection(&fixture.cassie, "ev"),
            source_identity: "events".to_owned(),
            batch_id: batch.to_owned(),
            lag: 0,
            events,
        })
        .expect("replay a batch");
}

/// Refs #1350. The changed rows and the stored group decide a count and a sum.
/// The bucket is read again only for what they leave open: a removed minimum or
/// maximum, and a sum that may have lost its last value.
#[test]
fn should_read_a_bucket_again_only_when_its_changes_do_not_decide_the_group() {
    // Arrange
    let fixture = sql_fixture(
        "rollup-group-deltas",
        &[
            "CREATE TABLE ev (id INT PRIMARY KEY, g TEXT NOT NULL, at TIMESTAMP NOT NULL, \
             amount INT, needed INT NOT NULL)",
            "CREATE INDEX ev_at ON ev USING time_series (at) \
             WITH (bucket_width = '1 day', partition_by = g)",
            "INSERT INTO ev VALUES (1, 'a', '2026-01-01T00:10:00Z', 5, 5), \
             (2, 'a', '2026-01-01T01:10:00Z', 1, 1), (3, 'a', '2026-01-01T02:10:00Z', 9, 9), \
             (4, 'b', '2026-01-01T02:10:00Z', NULL, 4)",
            "CREATE ROLLUP r ON ev USING time_bucket('1 day', at) GROUP BY g AGGREGATES \
             COUNT(*) AS total, SUM(needed) AS needs, SUM(amount) AS amounts, \
             MIN(needed) AS least, MAX(needed) AS most",
        ],
    );
    let totals = |filter: &str| {
        fixture.rows(&format!(
            "SELECT g, COUNT(*) AS total, SUM(needed) AS needs, SUM(amount) AS amounts, \
             MIN(needed) AS least, MAX(needed) AS most FROM ev {filter} \
             GROUP BY time_bucket('1 day', at), g ORDER BY time_bucket('1 day', at), g"
        ))
    };
    let steps = [
        (
            "INSERT INTO ev VALUES (5, 'a', '2026-01-01T03:10:00Z', 2, 2)",
            0,
        ),
        (
            "INSERT INTO ev VALUES (6, 'a', '2026-01-01T03:20:00Z', -7, 0)",
            0,
        ),
        (
            "INSERT INTO ev VALUES (7, 'a', '2026-01-01T03:30:00Z', NULL, 12)",
            0,
        ),
        (
            "INSERT INTO ev VALUES (8, 'b', '2026-01-01T03:30:00Z', NULL, 4)",
            0,
        ),
        (
            "INSERT INTO ev VALUES (9, 'b', '2026-01-01T03:40:00Z', 6, 4)",
            0,
        ),
        // A new group has no stored row.
        (
            "INSERT INTO ev VALUES (10, 'new', '2026-01-02T00:00:00Z', 3, 3)",
            1,
        ),
        ("UPDATE ev SET amount = 8, needed = 6 WHERE id = 1", 0),
        // A nullable sum may lose its last value.
        ("DELETE FROM ev WHERE id = 9", 2),
        // The least and the most value leave.
        ("DELETE FROM ev WHERE id = 6", 5),
        ("UPDATE ev SET needed = 7 WHERE id = 7", 5),
        // The group goes with its last row.
        ("DELETE FROM ev WHERE id = 10", 0),
    ];

    // Act
    let observed = steps.map(|(statement, _)| {
        let _ = fixture.rows(statement);
        let metrics = fixture.cassie.metrics();
        let read = metrics["rollups"]["last_incremental_groups"]
            .as_array()
            .expect("incremental group diagnostics")
            .iter()
            .map(|group| group["source_documents_read"].as_u64().expect("reads"))
            .sum::<u64>();
        let rewrites = rollup_counter(&fixture, "rewrite_hits");
        let derived = totals("");
        let rewritten = rollup_counter(&fixture, "rewrite_hits") - rewrites;
        (
            statement,
            read,
            rewritten,
            derived == totals("WHERE id >= 0"),
        )
    });

    // Assert
    assert_eq!(
        observed,
        steps.map(|(statement, read)| (statement, read, 1, true))
    );
}

/// Refs #1350. Scheduled retention deletes 256 rows at a time.
#[test]
fn should_refresh_only_the_changed_group_after_a_retention_sized_delete() {
    // Arrange
    let fixture = sql_fixture(
        "rollup-retention-sized-delete",
        &[
            "CREATE TABLE ev (id INT PRIMARY KEY, g TEXT NOT NULL, at TIMESTAMP NOT NULL, \
             amount INT NOT NULL)",
            "CREATE INDEX ev_at ON ev USING time_series (at) \
             WITH (bucket_width = '1 day', partition_by = g)",
            "INSERT INTO ev SELECT n, 'device-of-a-long-name-0001', \
             TIMESTAMP '2026-01-01 00:00:00', n FROM generate_series(1, 300) AS s(n)",
            "CREATE ROLLUP r ON ev USING time_bucket('1 day', at) GROUP BY g \
             AGGREGATES COUNT(*) AS total, SUM(amount) AS amounts",
        ],
    );
    let groups = rollup_counter(&fixture, "incremental_groups_recomputed");

    // Act
    let _ = fixture.rows("DELETE FROM ev WHERE id <= 256");

    // Assert
    let metrics = fixture.cassie.metrics();
    assert_eq!(metrics["rollups"]["last_incremental_fallback_reason"], "");
    assert_eq!(
        rollup_counter(&fixture, "incremental_groups_recomputed") - groups,
        1
    );
    assert_rollup_source_reads(&fixture, 0);
    let rewrites = rollup_counter(&fixture, "rewrite_hits");
    let derived = daily_amounts(&fixture, "");
    assert_eq!(rollup_counter(&fixture, "rewrite_hits") - rewrites, 1);
    assert_eq!(derived, daily_amounts(&fixture, "WHERE id >= 0"));
}

/// Refs #1350. One replay batch may change a document twice. A value that
/// joined the group and left it again does not keep a nullable sum non-null.
#[test]
fn should_match_the_source_when_one_batch_changes_a_document_twice() {
    // Arrange
    let endings = [
        Some(json!({"id": 2, "g": "a", "at": "2026-01-01T00:20:00Z", "amount": null})),
        None,
    ];

    // Act
    let observed = endings.map(|ending| {
        let fixture = daily_nullable_fixture("(1, 'a', '2026-01-01T00:10:00Z', NULL)");
        fixture.cassie.startup().expect("start the fixture");
        let amount = |amount: i64| {
            Some(json!({"id": 2, "g": "a", "at": "2026-01-01T00:20:00Z", "amount": amount}))
        };
        replay(&fixture, "first", vec![amount(10)]);
        let groups = rollup_counter(&fixture, "incremental_groups_recomputed");
        replay(&fixture, "second", vec![amount(5), ending]);
        let recomputed = rollup_counter(&fixture, "incremental_groups_recomputed") - groups;
        let rewrites = rollup_counter(&fixture, "rewrite_hits");
        let derived = daily_amounts(&fixture, "");
        let rewritten = rollup_counter(&fixture, "rewrite_hits") - rewrites;
        let source = daily_amounts(&fixture, "WHERE id >= 0");
        (recomputed, rewritten, derived, source)
    });

    // Assert
    for (recomputed, rewritten, derived, source) in observed {
        assert_eq!((recomputed, rewritten), (1, 1));
        assert_eq!(derived, source);
    }
}

/// Refs #1350. A group without a stored row is read from its source rows, so a
/// lost derived row neither restarts the group nor drops it.
#[test]
fn should_match_the_source_when_the_stored_group_is_missing() {
    // Arrange
    let changes = [
        "INSERT INTO ev VALUES (3, 'a', '2026-01-01T00:30:00Z', 4)",
        "UPDATE ev SET amount = 42 WHERE id = 2",
        "UPDATE ev SET at = '2026-01-01T05:00:00Z' WHERE id = 2",
        "DELETE FROM ev WHERE id = 2",
        "DELETE FROM ev WHERE g = 'a'",
    ];

    // Act
    let observed = changes.map(|change| {
        let fixture = daily_nullable_fixture(
            "(1, 'a', '2026-01-01T00:10:00Z', 1), (2, 'a', '2026-01-01T00:20:00Z', 2), \
             (9, 'b', '2026-01-01T00:20:00Z', 9)",
        );
        let _ = fixture.rows("DELETE FROM __cassie_rollup_r WHERE g = 'a'");
        let _ = fixture.rows(change);
        let rewrites = rollup_counter(&fixture, "rewrite_hits");
        let derived = daily_amounts(&fixture, "");
        let rewritten = rollup_counter(&fixture, "rewrite_hits") - rewrites;
        let source = daily_amounts(&fixture, "WHERE id >= 0");
        (change, rewritten, derived, source)
    });

    // Assert
    for (change, rewritten, derived, source) in observed {
        assert_eq!(rewritten, 1, "{change}");
        assert_eq!(derived, source, "{change}");
    }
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

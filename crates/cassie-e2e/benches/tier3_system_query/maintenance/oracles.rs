use cassie::types::{DataType, Value};
use cassie_engine::runtime::RuntimeMetricsSnapshot;

use super::{
    Fixture, RollupAmount, Workload, RETENTION_SQL, RETENTION_TABLE, ROLLUP_NAME, ROLLUP_TABLE,
};

pub(super) fn should_assign_distinct_scales_to_separate_fixtures() {
    // Arrange
    let retention = Workload::Retention;
    let rollup = Workload::Rollup;

    // Act
    let (_, retention_scale) = retention.case_labels();
    let (_, rollup_scale) = rollup.case_labels();

    // Assert
    assert_ne!(retention_scale, rollup_scale);
}

pub(super) fn should_configure_the_query_budget_for_each_fixture(
    fixture: &Fixture,
    workload: Workload,
) {
    // Arrange
    let expected_bytes = match workload {
        Workload::Retention => 134_217_728,
        Workload::Rollup => 536_870_912,
    };

    // Act
    let actual_bytes = fixture.cassie.runtime().limits().query_memory_budget_bytes;

    // Assert
    assert_eq!(actual_bytes, expected_bytes);
}

pub(super) fn should_preserve_the_cutoff_row_given_a_complete_retention_scan(fixture: &Fixture) {
    // Arrange
    let before = fixture.snapshot();
    let generation = fixture.generation();

    // Act
    let first = fixture.query(RETENTION_SQL);
    let second = fixture.query(RETENTION_SQL);

    // Assert
    for result in [&first, &second] {
        assert_eq!(result.command(), "ENFORCE RETENTION 0");
        assert_eq!(result.row_count(), 0);
    }
    assert_retention_work(fixture, &before, generation, 2);
    assert_retention_rows(fixture);
    drop((first, second));

    let tighter = fixture.query(
        "ENFORCE RETENTION POLICY bench_maintenance_retention_policy AT '2026-01-03T00:00:01Z'",
    );
    assert_eq!(tighter.command(), "ENFORCE RETENTION 1");
    drop(tighter);
    let remaining = fixture.query("SELECT COUNT(*) FROM bench_maintenance_retention WHERE id = 1");
    assert_eq!(remaining.rows(), &[vec![Value::Int64(0)]]);
}

pub(super) fn assert_retention_work(
    fixture: &Fixture,
    before: &RuntimeMetricsSnapshot,
    generation: u64,
    calls: u64,
) {
    let after = fixture.snapshot();
    let scans = &after.read_paths;
    let previous_scans = &before.read_paths;
    assert_eq!(
        scans.collection_scans - previous_scans.collection_scans,
        calls
    );
    assert_eq!(
        scans.collection_scan_rows - previous_scans.collection_scan_rows,
        calls * fixture.rows
    );
    assert_eq!(
        scans.last_collection_scan_collection,
        fixture
            .cassie
            .midge
            .canonical_collection_name(RETENTION_TABLE)
    );
    assert_eq!(
        after.retention.enforcements - before.retention.enforcements,
        calls
    );
    assert_eq!(after.retention.deleted_rows, before.retention.deleted_rows);
    assert_eq!(
        after.retention.skipped_rows - before.retention.skipped_rows,
        calls * 2
    );
    assert_eq!(after.retention.errors, before.retention.errors);
    assert_eq!(fixture.generation(), generation);

    let policies = fixture.cassie.midge.list_retention_policies().unwrap();
    assert_eq!(policies.len(), 1);
    let policy = &policies[0];
    assert_eq!(after.retention.last_policy, policy.name);
    assert_eq!(policy.collection, scans.last_collection_scan_collection);
    assert_eq!(policy.timestamp_field, "event_at");
    assert_eq!(policy.retention_duration, "1 DaY");
    assert_eq!(policy.state.as_str(), "ready");
    assert_eq!(policy.enforcement_mode.as_str(), "explicit");
    assert_eq!(policy.schedule_state.as_str(), "unscheduled");
    assert_eq!(policy.last_enforced_ms, Some(1_767_398_400_000));
    assert_eq!(policy.last_deleted_rows, 0);
    assert_eq!(policy.last_skipped_rows, 2);
    assert_eq!(policy.last_error, None);
    assert_eq!(policy.pending_cutoff_us, None);
    assert_eq!(policy.next_due_at_us, None);
    assert_eq!(policy.last_successful_cutoff_us, None);
}

pub(super) fn assert_retention_rows(fixture: &Fixture) {
    let sentinels = fixture
        .query("SELECT id, event_at FROM bench_maintenance_retention WHERE id <= 4 ORDER BY id");
    assert_eq!(
        sentinels.rows(),
        &[
            vec![
                Value::Int64(1),
                Value::String("2026-01-02T00:00:00Z".into())
            ],
            vec![
                Value::Int64(2),
                Value::String("2026-01-03T06:00:00Z".into())
            ],
            vec![Value::Int64(3), Value::Null],
            vec![Value::Int64(4), Value::Null],
        ]
    );
}

pub(super) fn should_publish_only_the_updated_daily_rollup_group(fixture: &Fixture) {
    // Arrange
    let source = fixture.cassie.midge.canonical_collection_name(ROLLUP_TABLE);
    assert_eq!(
        fixture.cassie.catalog.field_type(&source, "amount"),
        Some(DataType::Int)
    );
    assert_rollup_rows(fixture, RollupAmount::Low);

    for amount in [RollupAmount::High, RollupAmount::Low] {
        let before = fixture.snapshot();
        let generation = fixture.generation();

        // Act
        let result = fixture.query(amount.sql());

        // Assert
        assert_eq!(result.command(), "UPDATE 1");
        assert_eq!(result.row_count(), 0);
        drop(result);
        assert_rollup_work(fixture, &before, generation, 1);
        assert_rollup_rows(fixture, amount);
    }
}

pub(super) fn assert_rollup_work(
    fixture: &Fixture,
    before: &RuntimeMetricsSnapshot,
    generation: u64,
    calls: u64,
) {
    let after = fixture.snapshot();
    let rollup = &after.rollups;
    let previous = &before.rollups;
    assert_eq!(rollup.refreshes - previous.refreshes, calls);
    assert_eq!(
        rollup.incremental_groups_recomputed - previous.incremental_groups_recomputed,
        calls
    );
    assert_eq!(rollup.last_incremental_groups.len(), 1);
    assert_eq!(rollup.last_incremental_groups[0].device, "selected");
    assert_eq!(
        rollup.last_incremental_groups[0].bucket,
        "2026-01-01T00:00:00Z"
    );
    assert_eq!(rollup.last_incremental_fallback_reason, "");
    assert_eq!(rollup.fallback_scans, previous.fallback_scans);
    assert_eq!(rollup.stale_fallbacks, previous.stale_fallbacks);
    assert_eq!(
        after.read_paths.dml_keyed_row_lookups_total
            - before.read_paths.dml_keyed_row_lookups_total,
        calls
    );
    assert_eq!(
        after.read_paths.dml_full_scan_total,
        before.read_paths.dml_full_scan_total
    );
    assert_eq!(
        after.read_paths.collection_scans,
        before.read_paths.collection_scans
    );
    assert_eq!(fixture.generation(), generation + calls);

    let midge = &fixture.cassie.midge;
    let rollups = midge.list_rollups().unwrap();
    assert_eq!(rollups.len(), 1);
    let metadata = &rollups[0];
    let name = midge.canonical_collection_name(ROLLUP_NAME);
    let source = midge.canonical_collection_name(ROLLUP_TABLE);
    assert_eq!(metadata.name, name);
    assert_eq!(metadata.source_collection, source);
    assert_eq!(rollup.last_rollup, name);
    assert_eq!(metadata.state.as_str(), "ready");
    assert_eq!(
        metadata.refresh_cursor.source_generation,
        generation + calls
    );
    assert_eq!(metadata.refresh_cursor.lag_rows, 0);
    assert!(!midge.has_rollup_maintenance_debt(&source).unwrap());
}

pub(super) fn assert_rollup_rows(fixture: &Fixture, amount: RollupAmount) {
    const QUERY: &str =
        "SELECT time_bucket('1 day', event_at) AS bucket, device, COUNT(*) AS total,
        SUM(amount) AS amount_sum, MIN(amount) AS amount_min, MAX(amount) AS amount_max
        FROM bench_maintenance_rollup GROUP BY time_bucket('1 day', event_at), device
        ORDER BY bucket, device";
    let name = fixture.cassie.midge.canonical_collection_name(ROLLUP_NAME);
    let explain = fixture.query(&format!("EXPLAIN {QUERY}"));
    let [row] = explain.rows() else {
        panic!("expected one plan row");
    };
    assert!(
        matches!(&row[..], [Value::String(plan)] if plan.contains(&format!("rollup_rewrite={name}")))
    );
    drop(explain);

    let before = fixture.snapshot();
    let result = fixture.query(QUERY);
    assert_eq!(result.columns()[3].type_oid, DataType::BigInt.type_oid());
    let (sum, min, max) = match amount {
        RollupAmount::Low => (16, 2, 9),
        RollupAmount::High => (27, 5, 13),
    };
    let noise = i64::try_from(fixture.rows).unwrap() - 3;
    assert_eq!(
        result.rows(),
        &[
            vec![
                Value::String("2026-01-01T00:00:00Z".into()),
                Value::String("selected".into()),
                Value::Int64(3),
                Value::Int64(sum),
                Value::Int64(min),
                Value::Int64(max),
            ],
            vec![
                Value::String("2026-02-01T00:00:00Z".into()),
                Value::String("noise".into()),
                Value::Int64(noise),
                Value::Int64(4 * noise),
                Value::Int64(4),
                Value::Int64(4),
            ],
        ]
    );
    let after = fixture.snapshot();
    assert_eq!(after.rollups.rewrite_hits - before.rollups.rewrite_hits, 1);
    assert_eq!(after.rollups.fallback_scans, before.rollups.fallback_scans);
}

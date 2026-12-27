use cassie_catalog::catalog::RollupMeta;
use cassie_maintenance::rollups::group_payload::aggregate_group_payload;
use cassie_maintenance::rollups::incremental::{
    affected_groups, group_key, supported_aggregates, AffectedGroupError, AffectedGroups,
    AggregateField, AggregateKind, AggregateSpec, GroupChange, GroupKey, StoredAggregate,
    MAX_AFFECTED_GROUPS,
};
use serde_json::{json, Value};

pub fn changes(size: usize) -> Vec<GroupChange<usize>> {
    (0..size)
        .map(|index| match index {
            0 => GroupChange {
                before: Some(0),
                after: Some(1),
            },
            1 => GroupChange {
                before: Some(1),
                after: Some(2),
            },
            2 => GroupChange {
                before: Some(2),
                after: Some(2),
            },
            _ => GroupChange {
                before: None,
                after: Some(index),
            },
        })
        .collect()
}

pub fn determine_groups(
    changes: &[GroupChange<usize>],
) -> (Result<AffectedGroups, AffectedGroupError>, usize) {
    let mut consumed = 0;
    let result = affected_groups(
        changes.iter().copied().inspect(|_| consumed += 1),
        |index| {
            let seconds = if index % 2 == 0 { -1 } else { 1 };
            Some(group_key(seconds, format!("account-{index}")))
        },
    );
    (result, consumed)
}

pub fn should_include_old_new_and_unchanged_groups_or_reject_over_cap(
    changes: &[GroupChange<usize>],
    size: usize,
) {
    // Arrange
    assert_eq!(MAX_AFFECTED_GROUPS, 256);
    let expected = (0..size).map(|index| {
        let bucket_seconds = if index % 2 == 0 { -86_400 } else { 0 };
        let group = GroupKey {
            bucket_seconds,
            partition: format!("account-{index}"),
            second_partition: None,
        };
        let delta = match index {
            0 => -1,
            1 => 0,
            _ => 1,
        };
        (group, delta)
    });
    // Act
    let (result, consumed) = determine_groups(changes);
    // Assert
    assert_eq!(consumed, size);
    if size > 256 {
        assert_eq!(result.unwrap_err(), AffectedGroupError::InvalidOrOverLimit);
    } else {
        let groups = result.expect("groups within the calculation bound");
        assert_eq!(groups.deltas().len(), size);
        assert!(!groups.is_empty());
        assert!(groups.retained_bytes() > 0);
        for (key, expected_delta) in expected {
            assert_eq!(groups.deltas().get(&key), Some(&expected_delta));
        }
    }
}

pub fn should_reject_invalid_images_and_reports_over_the_retained_byte_limit() {
    // Arrange
    let new_row = [GroupChange {
        before: None,
        after: Some(7),
    }];
    // Act
    let invalid = affected_groups(new_row, |_| None);
    let oversized = affected_groups(new_row, |_| Some(group_key(0, "x".repeat(65_536))));
    // Assert
    assert_eq!(invalid.unwrap_err(), AffectedGroupError::InvalidOrOverLimit);
    assert_eq!(
        oversized.unwrap_err(),
        AffectedGroupError::InvalidOrOverLimit
    );
}

pub fn select_aggregates(meta: &RollupMeta) -> Option<Vec<AggregateSpec>> {
    let fields = [
        AggregateField {
            name: "event",
            is_supported_integer: false,
        },
        AggregateField {
            name: "amount",
            is_supported_integer: true,
        },
    ];
    supported_aggregates(
        meta.aggregates.iter().map(|aggregate| StoredAggregate {
            alias: &aggregate.alias,
            expression: &aggregate.expression,
        }),
        &fields.into_iter(),
    )
}

pub fn should_map_only_supported_integer_aggregates(meta: &RollupMeta) {
    // Arrange
    let expected = [
        ("n", AggregateKind::Count),
        ("total", AggregateKind::Sum("amount".to_owned())),
        ("low", AggregateKind::Min("amount".to_owned())),
        ("high", AggregateKind::Max("amount".to_owned())),
    ];
    // Act
    let actual = select_aggregates(meta).expect("supported definition");
    // Assert
    for (aggregate, (alias, kind)) in actual.iter().zip(expected) {
        assert_eq!(aggregate.alias, alias);
        assert_eq!(aggregate.kind, kind);
    }
    assert_eq!(actual.len(), 4);
    for expression in [
        "count(amount)",
        "sum(amount + 1)",
        "sum(event)",
        "sum(DISTINCT amount)",
    ] {
        let mut changed = meta.clone();
        expression.clone_into(&mut changed.aggregates[1].expression);
        assert!(select_aggregates(&changed).is_none(), "{expression}");
    }
}

pub fn source_rows(size: usize) -> Vec<Value> {
    (0..size)
        .map(|index| match index % 4 {
            0 => json!({"amount": -3}),
            1 => json!({"amount": null}),
            2 => json!({"amount": 8}),
            _ => json!({"other": 33}),
        })
        .collect()
}

pub fn group() -> GroupKey {
    GroupKey {
        bucket_seconds: -86_400,
        partition: "west".to_owned(),
        second_partition: None,
    }
}

pub fn payload(
    meta: &RollupMeta,
    group: &GroupKey,
    rows: &[Value],
    aggregates: &[AggregateSpec],
) -> Result<Value, String> {
    aggregate_group_payload(meta, group, rows, |row| row, aggregates)
}

pub fn should_compute_count_sum_min_max_and_report_precise_payload_errors(
    meta: &RollupMeta,
    group: &GroupKey,
    rows: &[Value],
    aggregates: &[AggregateSpec],
) {
    // Arrange
    let expected_sum = (rows.len() / 4) * 5;
    let all_null = [json!({"amount": null}), json!({})];
    let non_integer = [json!({"amount": "8"})];
    let overflow = [json!({"amount": i64::MAX}), json!({"amount": 1})];
    // Act
    let result = payload(meta, group, rows, aggregates);
    let null_result = payload(meta, group, &all_null, aggregates);
    let invalid = payload(meta, group, &non_integer, aggregates);
    let overflow = payload(meta, group, &overflow, aggregates);
    // Assert
    assert_eq!(
        result.expect("complete aggregate payload"),
        json!({"bucket": "1969-12-31T00:00:00Z", "partition": "west",
               "n": rows.len(), "total": expected_sum, "low": -3, "high": 8})
    );
    assert_eq!(
        null_result.expect("count with no numeric values"),
        json!({"bucket": "1969-12-31T00:00:00Z", "partition": "west",
               "n": 2, "total": null, "low": null, "high": null})
    );
    assert_eq!(
        invalid.unwrap_err(),
        "incremental rollup source field 'amount' is not an integer"
    );
    assert_eq!(overflow.unwrap_err(), "rollup SUM overflow");
}

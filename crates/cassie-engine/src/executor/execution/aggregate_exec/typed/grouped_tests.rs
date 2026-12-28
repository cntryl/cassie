//! The grouped kernel keeps live memory bounded by groups and honors controls.
use super::grouped::DISPATCH;
use super::*;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use cassie_runtime::CassieError;
use std::time::Instant;

const GROUPS: usize = 8;
const SUMMARY: &str = "SELECT g, COUNT(*) AS c, COUNT(v) AS cv, SUM(v) AS s, MIN(v) AS lo, \
    MAX(v) AS hi, AVG(v) AS a FROM facts GROUP BY g";

fn fixture() -> (Cassie, CassieSession) {
    fixture_with_workers(1)
}

fn fixture_with_workers(workers: usize) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.parallel_aggregation_workers = workers;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE facts (g INT, v BIGINT, f FLOAT)",
            vec![],
        )
        .expect("table");
    (cassie, session)
}

fn insert_rows(cassie: &Cassie, session: &CassieSession, rows: std::ops::Range<usize>) {
    let _ = session;
    cassie
        .midge
        .put_fresh_documents(
            "facts",
            rows.map(|row| {
                (
                    Some(format!("{row:08}")),
                    serde_json::json!({"g": row % GROUPS, "v": row, "f": row % 7}),
                )
            })
            .collect(),
        )
        .expect("rows");
}

fn plan(cassie: &Cassie, session: &CassieSession, sql: &str) -> LogicalPlan {
    let statement = crate::sql::parse_statement(sql).expect("statement");
    super::super::super::build_logical_plan_in_session(cassie, Some(session), &statement)
        .expect("plan")
}

fn controls(cassie: &Cassie) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now())
}

fn controls_with_budget(cassie: &Cassie, budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..cassie.runtime.limits()
        },
        Instant::now(),
    )
}

/// Runs the grouped kernel and returns its peak admitted bytes.
fn peak_for(cassie: &Cassie, session: &CassieSession, sql: &str) -> usize {
    let plan = plan(cassie, session, sql);
    let controls = controls(cassie);
    let rows = try_execute(
        cassie,
        Some(session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("grouped run")
    .expect("grouped kernel serves the query");
    assert_eq!(rows.len(), GROUPS);
    drop(rows);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    controls.peak_query_memory_bytes()
}

#[test]
fn should_keep_peak_query_memory_independent_of_input_rows_with_constant_groups() {
    // Arrange
    let (cassie, session) = fixture();
    let batch = crate::executor::batch::DEFAULT_BATCH_SIZE;
    insert_rows(&cassie, &session, 0..2 * batch);
    // Act
    let single = peak_for(&cassie, &session, SUMMARY);
    insert_rows(&cassie, &session, 2 * batch..8 * batch);
    let quadruple = peak_for(&cassie, &session, SUMMARY);
    // Assert
    assert!(single > 0);
    assert_eq!(quadruple, single);
}

/// Refs #1869.
#[test]
fn should_admit_the_grouped_query_at_exactly_its_peak_bytes() {
    // Arrange
    // Enough groups that the kernel's peak clears its one-batch admission floor,
    // so one byte less is a memory refusal and not a decline.
    const WIDE_GROUPS: usize = 512;
    let (cassie, session) = fixture();
    cassie
        .midge
        .put_fresh_documents(
            "facts",
            (0..3 * crate::executor::batch::DEFAULT_BATCH_SIZE)
                .map(|row| {
                    (
                        Some(format!("{row:08}")),
                        serde_json::json!({"g": row % WIDE_GROUPS, "v": row, "f": row % 7}),
                    )
                })
                .collect(),
        )
        .expect("rows");
    let plan = plan(&cassie, &session, SUMMARY);
    let measured = controls(&cassie);
    let rows = try_execute(
        &cassie,
        Some(&session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &measured,
    )
    .expect("grouped run")
    .expect("grouped kernel serves the query");
    assert_eq!(rows.len(), WIDE_GROUPS);
    drop(rows);
    let needed = measured.peak_query_memory_bytes();
    let below = controls_with_budget(&cassie, needed - 1);
    let exact = controls_with_budget(&cassie, needed);
    below.statement_work().observe_source_reads();
    exact.statement_work().observe_source_reads();
    // Act
    let rejected = try_execute(
        &cassie,
        Some(&session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &below,
    );
    let admitted = try_execute(
        &cassie,
        Some(&session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &exact,
    );
    // Assert
    assert!(matches!(
        rejected,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(below.current_query_memory_bytes(), 0);
    assert_eq!(
        exact.statement_work().read_counts().typed_grouped_aggregate,
        cassie_runtime::controls::TypedAggregateCounts {
            attempts: 1,
            declines: 0,
            completions: 1,
        }
    );
    assert_eq!(
        below.statement_work().read_counts().typed_grouped_aggregate,
        cassie_runtime::controls::TypedAggregateCounts {
            attempts: 1,
            declines: 0,
            completions: 0,
        }
    );
    assert_eq!(
        admitted.expect("admitted").expect("served").len(),
        WIDE_GROUPS
    );
}

/// Refs #1869.
#[test]
fn should_cancel_after_a_completed_batch_without_partial_output() {
    // Arrange
    let (cassie, session) = fixture();
    insert_rows(
        &cassie,
        &session,
        0..3 * crate::executor::batch::DEFAULT_BATCH_SIZE,
    );
    let plan = plan(&cassie, &session, SUMMARY);
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &cassie.runtime.limits(),
        Instant::now(),
        cancellation.clone(),
    );
    controls.statement_work().observe_source_reads();
    let _probe = workers::WaveCancellationProbe::arm(cancellation);
    let before = cassie.runtime.snapshot().parallel_aggregation;
    // Act
    let failure = try_execute(
        &cassie,
        Some(&session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect_err("cancellation after the first batch");
    // Assert
    let after = cassie.runtime.snapshot().parallel_aggregation;
    assert!(failure.to_string().contains("cancel"));
    assert_eq!(
        controls
            .statement_work()
            .read_counts()
            .typed_grouped_aggregate,
        cassie_runtime::controls::TypedAggregateCounts {
            attempts: 1,
            declines: 0,
            completions: 0,
        }
    );
    assert_eq!(after.fallback_aggregations, before.fallback_aggregations);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_see_an_extremum_that_only_exists_in_the_second_batch() {
    // Arrange
    let (cassie, session) = fixture();
    let batch = crate::executor::batch::DEFAULT_BATCH_SIZE;
    let late = batch + 76;
    cassie
        .midge
        .put_fresh_documents(
            "facts",
            (0..batch + 100)
                .map(|row| {
                    let v = match row {
                        late_row if late_row == late => serde_json::json!(1_000_000),
                        null_row if null_row == late + 1 => serde_json::Value::Null,
                        row => serde_json::json!(row),
                    };
                    (
                        Some(format!("{row:08}")),
                        serde_json::json!({"g": row % GROUPS, "v": v, "f": 1}),
                    )
                })
                .collect(),
        )
        .expect("rows");
    let sql = "SELECT g, MAX(v) AS hi, MIN(v) AS lo, COUNT(v) AS cv, COUNT(*) AS c \
               FROM facts GROUP BY g";
    // Act
    let typed = cassie.execute_sql(&session, sql, vec![]).expect("typed");
    let reason = cassie
        .runtime
        .snapshot()
        .parallel_aggregation
        .last_fallback_reason;
    let forced_row_path = cassie
        .execute_sql(&session, &format!("{sql} HAVING COUNT(*) > 0"), vec![])
        .expect("row path");
    // Assert
    let group = late % GROUPS;
    assert_eq!(reason, DISPATCH);
    assert_eq!(typed.rows(), forced_row_path.rows());
    assert_eq!(typed.rows()[group][1], Value::Int64(1_000_000));
    assert_eq!(
        typed.rows()[group][0],
        Value::Int64(i64::try_from(group).expect("group"))
    );
}

#[test]
fn should_return_no_groups_for_empty_inputs() {
    // Arrange
    let (cassie, session) = fixture();
    // Act
    let empty = cassie
        .execute_sql(
            &session,
            "SELECT g, COUNT(*) AS c FROM facts GROUP BY g",
            vec![],
        )
        .expect("empty table");
    insert_rows(&cassie, &session, 0..10);
    let selected_none = cassie
        .execute_sql(
            &session,
            "SELECT g, COUNT(*) AS c FROM facts WHERE v > 1000 GROUP BY g",
            vec![],
        )
        .expect("empty selection");
    // Assert
    assert_eq!(empty.rows().len(), 0);
    assert_eq!(selected_none.rows().len(), 0);
    assert_eq!(
        cassie
            .runtime
            .snapshot()
            .parallel_aggregation
            .last_fallback_reason,
        DISPATCH
    );
}

#[test]
fn should_keep_prepared_parameters_on_the_typed_path() {
    // Arrange
    let (cassie, session) = fixture();
    insert_rows(&cassie, &session, 0..64);
    let sql = "SELECT g, SUM(v) AS s FROM facts WHERE v > $1 GROUP BY g";
    // Act
    let typed = cassie
        .execute_sql(&session, sql, vec![Value::Int64(40)])
        .expect("typed");
    let reason = cassie
        .runtime
        .snapshot()
        .parallel_aggregation
        .last_fallback_reason;
    let forced_row_path = cassie
        .execute_sql(
            &session,
            &format!("{sql} HAVING COUNT(*) > 0"),
            vec![Value::Int64(40)],
        )
        .expect("row path");
    // Assert
    assert_eq!(reason, DISPATCH);
    assert_eq!(typed.rows(), forced_row_path.rows());
    assert_eq!(typed.rows().len(), GROUPS);
}

#[test]
fn should_report_aggregate_overflow_like_the_row_path() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .midge
        .put_fresh_documents(
            "facts",
            vec![
                (
                    Some("a".into()),
                    serde_json::json!({"g": 1, "v": i64::MAX, "f": 1.0e308}),
                ),
                (
                    Some("b".into()),
                    serde_json::json!({"g": 1, "v": i64::MAX, "f": 1.0e308}),
                ),
                (
                    Some("c".into()),
                    serde_json::json!({"g": 2, "v": 1, "f": 1.5}),
                ),
            ],
        )
        .expect("rows");
    for sql in [
        "SELECT g, SUM(v) AS s, AVG(v) AS a FROM facts GROUP BY g",
        "SELECT g, SUM(f) AS s FROM facts GROUP BY g",
        "SELECT g, AVG(f) AS a FROM facts GROUP BY g",
    ] {
        // Act
        let typed = cassie
            .execute_sql(&session, sql, vec![])
            .map(|result| result.rows().to_vec())
            .map_err(|error| error.to_string());
        let row = cassie
            .execute_sql(&session, &format!("{sql} HAVING COUNT(*) > 0"), vec![])
            .map(|result| result.rows().to_vec())
            .map_err(|error| error.to_string());
        // Assert
        assert!(typed == row, "{sql}");
    }
    let overflow = cassie.execute_sql(
        &session,
        "SELECT g, SUM(f) AS s FROM facts GROUP BY g",
        vec![],
    );
    assert!(overflow.is_err());
}

fn nullable_ordered_fixture() -> (Cassie, CassieSession, LogicalPlan) {
    let (cassie, session) = fixture();
    cassie
        .midge
        .put_fresh_documents(
            "facts",
            [Some(1), None, Some(2), Some(1)]
                .into_iter()
                .enumerate()
                .map(|(index, group)| (Some(format!("{index}")), serde_json::json!({"g": group})))
                .collect(),
        )
        .expect("nullable groups");
    let ordered = plan(
        &cassie,
        &session,
        "SELECT g, COUNT(*) AS c FROM facts GROUP BY g ORDER BY g DESC NULLS FIRST",
    );
    (cassie, session, ordered)
}

#[test]
fn should_order_nullable_groups_descending_with_nulls_first() {
    // Arrange
    let (cassie, session, ordered) = nullable_ordered_fixture();
    let controls = controls(&cassie);

    // Act
    let rows = try_execute(
        &cassie,
        Some(&session),
        &ordered,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("ordered query")
    .expect("typed grouped output");

    // Assert
    assert_eq!(
        rows.iter()
            .map(|row| (row.entries()[0].1.clone(), row.entries()[1].1.clone()))
            .collect::<Vec<_>>(),
        [
            (Value::Null, Value::Int64(1)),
            (Value::Int64(2), Value::Int64(1)),
            (Value::Int64(1), Value::Int64(2)),
        ]
    );
    drop(rows);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_decline_ordered_grouping_with_a_shadowed_key() {
    // Arrange
    let (cassie, session, mut ambiguous) = nullable_ordered_fixture();
    let SelectItem::Function { alias, .. } = &mut ambiguous.projection[1] else {
        panic!("expected a count projection");
    };
    *alias = Some("g".to_owned());
    let controls = controls(&cassie);

    // Act
    let declined = try_execute(
        &cassie,
        Some(&session),
        &ambiguous,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    );

    // Assert
    assert!(declined.expect("ambiguous query").is_none());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_fold_the_ordered_row_groups_serially_when_worker_permits_are_held() {
    // Arrange
    let (cassie, session) = fixture_with_workers(4);
    insert_rows(&cassie, &session, 0..257);
    let ordered = plan(
        &cassie,
        &session,
        "SELECT g, COUNT(*) FROM facts GROUP BY g ORDER BY g",
    );
    let held = cassie
        .runtime
        .try_acquire_operator_workers(4)
        .expect("all permits");
    let before = cassie.runtime.snapshot().parallel_aggregation;
    let controls = controls(&cassie);

    // Act
    let rows = try_execute(
        &cassie,
        Some(&session),
        &ordered,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("serial query")
    .expect("typed grouped output");
    let after = cassie.runtime.snapshot().parallel_aggregation;
    drop(held);

    // Assert
    assert_eq!(rows.len(), GROUPS);
    assert_eq!(rows[0].entries()[1].1, Value::Int64(33));
    assert!(rows
        .iter()
        .skip(1)
        .all(|row| row.entries()[1].1 == Value::Int64(32)));
    assert_eq!(after.aggregations, before.aggregations);
    assert_eq!(after.workers, before.workers);
    assert_eq!(after.last_fallback_reason, "typed-worker-budget");
    drop(rows);
    assert_eq!(cassie.runtime.snapshot().runtime.active_operator_workers, 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_ordered_row_group_workers_when_canceled_after_a_wave() {
    // Arrange
    let (cassie, session) = fixture_with_workers(2);
    insert_rows(&cassie, &session, 0..257);
    let ordered = plan(
        &cassie,
        &session,
        "SELECT g, SUM(v) FROM facts GROUP BY g ORDER BY g",
    );
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &cassie.runtime.limits(),
        Instant::now(),
        cancellation.clone(),
    );
    let _probe = workers::WaveCancellationProbe::arm(cancellation);
    let before = cassie.runtime.snapshot().parallel_aggregation;

    // Act
    let failure = try_execute(
        &cassie,
        Some(&session),
        &ordered,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect_err("cancellation after the first wave");

    // Assert
    let after = cassie.runtime.snapshot();
    assert!(failure.to_string().contains("cancel"));
    assert_eq!(after.parallel_aggregation.aggregations, before.aggregations);
    assert_eq!(
        after.parallel_aggregation.fallback_aggregations,
        before.fallback_aggregations
    );
    assert_eq!(after.runtime.active_operator_workers, 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_ordered_row_groups_when_a_later_batch_exceeds_the_budget() {
    // Arrange
    let (cassie, session) = fixture_with_workers(2);
    cassie
        .execute_sql(&session, "CREATE TABLE pressure (g TEXT)", vec![])
        .expect("text groups");
    // Complete one two-worker wave before reaching a single oversized key.
    let oversized_key = "x".repeat(1024 * 1024);
    cassie
        .midge
        .put_fresh_documents(
            "pressure",
            (0..512)
                .map(|index| {
                    (
                        Some(format!("{index:04}")),
                        serde_json::json!({"g": "small"}),
                    )
                })
                .chain([(
                    Some("zzzz".to_owned()),
                    serde_json::json!({"g": oversized_key}),
                )])
                .collect(),
        )
        .expect("seed the tail of the ordered scan");
    let ordered = plan(
        &cassie,
        &session,
        "SELECT g, COUNT(*) FROM pressure GROUP BY g ORDER BY g",
    );
    let controls = controls_with_budget(&cassie, 768 * 1024);
    let before = cassie.runtime.snapshot().parallel_aggregation;
    let reads = cassie.metrics()["storage"]["data"]["reads"]
        .as_u64()
        .expect("data read count");

    // Act
    let refused = try_execute(
        &cassie,
        Some(&session),
        &ordered,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    );

    // Assert
    let after = cassie.runtime.snapshot();
    assert!(matches!(
        refused,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(cassie.metrics()["storage"]["data"]["reads"], reads + 2);
    assert_eq!(after.parallel_aggregation.aggregations, before.aggregations);
    assert_eq!(
        after.parallel_aggregation.fallback_aggregations,
        before.fallback_aggregations
    );
    assert_eq!(after.runtime.active_operator_workers, 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_decline_ordered_aggregates_with_heap_owned_states() {
    // Arrange
    let (cassie, session) = fixture_with_workers(2);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE heap_groups (g TEXT, payload TEXT, n NUMERIC)",
            vec![],
        )
        .expect("declare heap-owned aggregate inputs");
    let controls = controls(&cassie);

    // Act
    for function in ["MIN(payload)", "MAX(payload)", "SUM(n)", "AVG(n)"] {
        let ordered = plan(
            &cassie,
            &session,
            &format!("SELECT g, {function} FROM heap_groups GROUP BY g ORDER BY g"),
        );
        let result = try_execute(
            &cassie,
            Some(&session),
            &ordered,
            &[],
            &std::collections::HashMap::new(),
            &controls,
        )
        .expect("heap-owned aggregate uses the existing path");

        // Assert
        assert!(
            result.is_none(),
            "typed ordered aggregate retained {function}"
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_preserve_the_session_in_an_ordered_aggregate_filter() {
    // Arrange
    let (cassie, session) = fixture_with_workers(2);
    for sql in [
        "CREATE TABLE flags (g INT, flag BOOLEAN)",
        "INSERT INTO flags (g, flag) VALUES (2, true), (1, true), (1, false)",
        "CREATE SEQUENCE ordered_filter_seq START WITH 7",
        "SELECT nextval('ordered_filter_seq')",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("prepare the session-dependent filter fixture");
    }
    let sql = "SELECT g, bool_and(flag) FILTER (WHERE currval('ordered_filter_seq') = 7)                FROM flags GROUP BY g ORDER BY g";
    let ordered = plan(&cassie, &session, sql);
    let controls = controls(&cassie);

    // Act
    let typed = try_execute(
        &cassie,
        Some(&session),
        &ordered,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    );
    let result = cassie.execute_sql(&session, sql, vec![]);

    // Assert
    assert!(typed
        .expect("decline the session-dependent filter")
        .is_none());
    assert_eq!(
        result.expect("evaluate the filter with the session").rows(),
        [
            vec![Value::Int64(1), Value::Bool(false)],
            vec![Value::Int64(2), Value::Bool(true)],
        ]
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_order_groups_that_pass_a_having_on_a_hidden_aggregate() {
    // Arrange
    let (cassie, session, _) = nullable_ordered_fixture();
    let every = plan(
        &cassie,
        &session,
        "SELECT g FROM facts GROUP BY g HAVING COUNT(*) >= 1 ORDER BY g DESC NULLS FIRST",
    );
    let repeated = plan(
        &cassie,
        &session,
        "SELECT g FROM facts GROUP BY g HAVING COUNT(*) > 1 ORDER BY g",
    );
    let controls = controls(&cassie);

    // Act
    let every = try_execute(
        &cassie,
        Some(&session),
        &every,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("ordered having query")
    .expect("typed grouped output");
    let repeated = try_execute(
        &cassie,
        Some(&session),
        &repeated,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("filtered having query")
    .expect("typed grouped output");

    // Assert
    let keys = |rows: &[BatchRow]| {
        rows.iter()
            .map(|row| {
                row.entries()
                    .iter()
                    .map(|(_, value)| value.clone())
                    .collect()
            })
            .collect::<Vec<Vec<Value>>>()
    };
    assert_eq!(
        keys(&every),
        [
            vec![Value::Null],
            vec![Value::Int64(2)],
            vec![Value::Int64(1)]
        ]
    );
    assert_eq!(keys(&repeated), [vec![Value::Int64(1)]]);
    drop((every, repeated));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_fold_runs_of_repeated_keys_into_the_groups_they_revisit() {
    // Arrange
    let (cassie, session) = fixture();
    // Runs of one key, a key revisited after another, and runs of NULL keys.
    let keys = [
        Some(1),
        Some(1),
        Some(2),
        Some(1),
        None,
        None,
        Some(2),
        Some(2),
    ];
    cassie
        .midge
        .put_fresh_documents(
            "facts",
            keys.into_iter()
                .enumerate()
                .map(|(index, group)| {
                    (
                        Some(format!("{index:02}")),
                        serde_json::json!({"g": group, "v": index}),
                    )
                })
                .collect(),
        )
        .expect("runs of keys");
    let summed = plan(
        &cassie,
        &session,
        "SELECT g, COUNT(*), SUM(v) FROM facts GROUP BY g ORDER BY g NULLS FIRST",
    );
    let controls = controls(&cassie);

    // Act
    let rows = try_execute(
        &cassie,
        Some(&session),
        &summed,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    )
    .expect("grouped runs")
    .expect("typed grouped output");

    // Assert
    let groups = rows
        .iter()
        .map(|row| {
            row.entries()
                .iter()
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        groups,
        [
            vec![Value::Null, Value::Int64(2), Value::Int64(9)],
            vec![Value::Int64(1), Value::Int64(3), Value::Int64(4)],
            vec![Value::Int64(2), Value::Int64(3), Value::Int64(15)],
        ]
    );
}

/// Refs #1851.
#[test]
fn should_fold_masked_ledger_sums_after_a_where_filter() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE ledger (g INT, picked BOOLEAN, side TEXT, booked DATE, debit INT, credit INT)",
        "INSERT INTO ledger VALUES          (1, true, 'debit', '2026-01-01', 7, NULL),          (1, true, 'credit', '2026-01-02', NULL, 4),          (1, NULL, 'credit', '2026-01-02', NULL, 99),          (1, true, NULL, '2026-01-02', 99, 99),          (1, true, 'debit', NULL, 99, NULL),          (1, true, 'debit', '2026-01-02', NULL, NULL),          (0, true, 'credit', '2026-01-02', NULL, 99)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("ledger fixture");
    }
    let sql = "SELECT g,         SUM(CASE WHEN picked AND side = 'debit' AND booked >= DATE '2026-01-01' THEN debit ELSE 0 END),         SUM(CASE WHEN picked AND side = 'credit' AND booked >= DATE '2026-01-01' THEN credit ELSE 0 END)         FROM ledger WHERE g > 0 GROUP BY g";
    let plan = plan(&cassie, &session, sql);
    let controls = controls(&cassie);

    // Act
    let typed = try_execute(
        &cassie,
        Some(&session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &controls,
    );

    // Assert
    let rows = typed.expect("grouped evaluation").expect("typed fold");
    assert_eq!(rows.len(), 1);
    let entries = rows[0].entries();
    assert_eq!(entries[0].1, Value::Int64(1));
    assert_eq!(entries[1].1, Value::Int64(7));
    assert_eq!(entries[2].1, Value::Int64(4));
}

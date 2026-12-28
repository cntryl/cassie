use std::time::Instant;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;
use cassie_runtime::controls::{
    ExecutionSettings, QueryCancellationHandle, QueryExecutionControls,
};
use cassie_runtime::CassieError;
fn configured_cassie(memory_budget: usize) -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = memory_budget;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_scan_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("configured cassie");
    cassie.startup().expect("startup");
    cassie
}

fn seed_indexed_rows(cassie: &Cassie, session: &cassie::app::CassieSession, table: &str) {
    seed_indexed_rows_with_first_id_prefix(cassie, session, table, "");
}

fn seed_indexed_rows_with_first_id_prefix(
    cassie: &Cassie,
    session: &cassie::app::CassieSession,
    table: &str,
    first_id_prefix: &str,
) {
    cassie
        .execute_sql(
            session,
            &format!("CREATE TABLE {table} (score BIGINT, label TEXT)"),
            vec![],
        )
        .expect("create table");
    for score in 0..32_i64 {
        cassie
            .midge
            .put_document(
                table,
                Some(if score == 0 {
                    format!("{first_id_prefix}row-{score:04}")
                } else {
                    format!("row-{score:04}")
                }),
                serde_json::json!({"score": score, "label": format!("label-{score:04}")}),
            )
            .expect("seed indexed row");
    }
    cassie
        .execute_sql(
            session,
            &format!("CREATE INDEX {table}_score_idx ON {table} USING btree (score)"),
            vec![],
        )
        .expect("create scalar index");
}

#[test]
fn should_apply_limit_while_iterating_scalar_index_entries() {
    // Arrange
    let _hook_guard = query_scan_control_test_guard();
    let cassie = configured_cassie(64 * 1_024);
    let session = cassie.create_session("tester", None);
    seed_indexed_rows(&cassie, &session, "controlled_scalar_limit");
    let before = cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT score FROM controlled_scalar_limit WHERE score >= 0 ORDER BY score LIMIT 2",
            vec![],
        )
        .expect("bounded scalar index read");
    let visited = cassie
        .midge
        .query_scan_entries_for_diagnostics()
        .saturating_sub(before);

    // Assert
    assert_eq!(
        result.rows(),
        vec![vec![Value::Int64(0)], vec![Value::Int64(1)]]
    );
    assert_eq!(visited, 2, "the native index scan must stop at LIMIT 2");
    drop(result);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"].as_u64(),
        Some(0)
    );
}

#[test]
fn should_reject_scalar_index_hit_before_retaining_it_given_low_memory() {
    // Arrange
    let _hook_guard = query_scan_control_test_guard();
    let table = "controlled_scalar_memory";
    let sql = "SELECT score FROM controlled_scalar_memory WHERE score >= 0 ORDER BY score LIMIT 1";
    let short_key_peak = {
        let cassie = configured_cassie(64 * 1_024);
        let session = cassie.create_session("tester", None);
        seed_indexed_rows(&cassie, &session, table);
        let before = cassie.midge.query_scan_entries_for_diagnostics();
        let (result, peak) = cassie
            .execute_sql_with_cancellation_converted(
                &session,
                sql,
                vec![],
                &QueryCancellationHandle::new(),
                |result, controls| Ok((result, controls.peak_query_memory_bytes())),
            )
            .expect("the same query must fit with an ordinary first index key");
        assert_eq!(result.rows(), [[Value::Int64(0)]]);
        assert_eq!(
            cassie.midge.query_scan_entries_for_diagnostics() - before,
            1
        );
        peak
    };
    // The encoded first hit retains this full identity in addition to the
    // index key framing and hit slot, so it cannot fit in the short-key budget.
    let long_id_prefix = "x".repeat(short_key_peak.max(4_096));

    // Act
    let observations = [1_024, short_key_peak].map(|memory_budget| {
        let cassie = configured_cassie(memory_budget);
        let session = cassie.create_session("tester", None);
        seed_indexed_rows_with_first_id_prefix(&cassie, &session, table, &long_id_prefix);
        let before_entries = cassie.midge.query_scan_entries_for_diagnostics();
        let before = cassie.metrics();
        let outcome = cassie.execute_sql(&session, sql, vec![]);
        let visited = cassie
            .midge
            .query_scan_entries_for_diagnostics()
            .saturating_sub(before_entries);
        // Retire even an unexpected successful payload before fixture cleanup/assertions.
        let error = outcome.err();
        let after = cassie.metrics();
        drop(session);
        drop(cassie);
        (memory_budget, error, visited, before, after)
    });

    // Assert
    for ((memory_budget, error, visited, before, after), expected_entries) in
        observations.into_iter().zip([0, 1])
    {
        let error = error.expect("the selected scalar frontier must exceed its query budget");
        assert!(matches!(error, CassieError::ResourceLimit(_)));
        assert_eq!(
            visited, expected_entries,
            "budget {memory_budget} must reject at its source-backed frontier: {error}"
        );
        assert_eq!(after["query"]["current_accounted_memory_bytes"], 0);
        assert_eq!(after["runtime"]["running_queries"], 0);
        assert_eq!(after["runtime"]["active_operator_workers"], 0);
        assert_eq!(
            after["query"]["rows_returned_total"],
            before["query"]["rows_returned_total"]
        );
    }
}

#[test]
fn should_cancel_at_a_deterministic_scalar_index_entry_without_leaking_reservations() {
    // Arrange
    let _hook_guard = query_scan_control_test_guard();
    let cassie = configured_cassie(64 * 1_024);
    let session = cassie.create_session("tester", None);
    seed_indexed_rows(&cassie, &session, "controlled_scalar_cancel");
    let before = cassie.midge.query_scan_entries_for_diagnostics();
    set_query_scan_cancellation_after_entries(Some(3));

    // Act
    let error = cassie
        .execute_sql(
            &session,
            "SELECT score FROM controlled_scalar_cancel WHERE score >= 0 ORDER BY score LIMIT 16",
            vec![],
        )
        .expect_err("the scalar index hook should cancel the query");
    set_query_scan_cancellation_after_entries(None);
    let visited = cassie
        .midge
        .query_scan_entries_for_diagnostics()
        .saturating_sub(before);

    // Assert
    assert!(matches!(error, CassieError::QueryCanceled));
    assert_eq!(visited, 3);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"].as_u64(),
        Some(0)
    );
}

#[test]
fn should_bound_mixed_direction_index_queries_given_a_finite_window() {
    // Arrange
    let _hook_guard = query_scan_control_test_guard();
    let cassie = configured_cassie(64 * 1_024);
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE mixed_scalar_budget (id TEXT, score BIGINT NOT NULL)",
            vec![],
        )
        .expect("create the covered scalar fixture");
    // The identities alone exceed the budget when the cursor retains all
    // candidates. A three-row window and one temporary row fit easily.
    let prefix = "x".repeat(1_024);
    let row_id = |rank| format!("{prefix}-row-{rank:03}");
    for rank in 0..80 {
        cassie
            .midge
            .put_document(
                "mixed_scalar_budget",
                Some(row_id(rank)),
                serde_json::json!({"id": "ordinary stored value", "score": rank % 4}),
            )
            .expect("seed the indexed score and independent row identity");
    }
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX mixed_scalar_budget_score_idx ON mixed_scalar_budget USING btree (score)",
            vec![],
        )
        .expect("create the covered score index");
    let ordered = "SELECT _id AS id FROM mixed_scalar_budget ORDER BY score DESC, _id ASC";
    let query = format!("{ordered} LIMIT 2 OFFSET 1");
    let before = cassie.metrics();
    let first_entry = cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    set_query_scan_cancellation_after_entries(Some(6));
    let canceled = cassie.execute_sql(&session, &query, vec![]);
    set_query_scan_cancellation_after_entries(None);
    let canceled_entries = cassie.midge.query_scan_entries_for_diagnostics() - first_entry;
    let canceled_memory = cassie.metrics()["query"]["current_accounted_memory_bytes"].clone();
    let result = cassie
        .execute_sql(&session, &query, vec![])
        .expect("the covered three-row window fits in 64 KiB");
    let after = cassie.metrics();
    let refused = cassie.execute_sql(&session, &format!("{ordered} LIMIT 80"), vec![]);

    // Assert
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(canceled_entries, 6);
    assert_eq!(canceled_memory, 0);
    assert_eq!(after["read_paths"]["last_index_scan_mode"], "prefix_scan");
    assert_eq!(after["read_paths"]["last_index_scan_rows"], 80);
    assert_eq!(
        after["read_paths"]["prefix_scans"].as_u64().unwrap(),
        before["read_paths"]["prefix_scans"].as_u64().unwrap() + 1
    );
    assert_eq!(result.columns().len(), 1);
    assert_eq!(result.columns()[0].name, "id");
    assert_eq!(result.columns()[0].type_oid, 25);
    assert_eq!(
        result.rows(),
        [[Value::String(row_id(7))], [Value::String(row_id(11))]]
    );
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    drop(result);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

const PRIMARY_KEY_WITH_RESIDUALS: &str =
    "SELECT id FROM lookup_orders WHERE tenant = 7 AND id = 1 AND status = 'open'";

fn seed_primary_key_orders(cassie: &Cassie, session: &cassie::app::CassieSession) {
    for sql in [
        "CREATE TABLE lookup_orders (id BIGINT PRIMARY KEY, tenant INT, status TEXT)",
        "INSERT INTO lookup_orders VALUES (1, 7, 'open'), (2, 7, 'closed'), (3, 3, 'open')",
        "INSERT INTO lookup_orders SELECT n, 3, 'open' FROM generate_series(4, 66) AS s(n)",
    ] {
        cassie
            .execute_sql(session, sql, vec![])
            .expect("seed orders");
    }
}

/// Refs #1859.
#[test]
fn should_cancel_a_primary_key_probe_with_residuals_before_reading_rows() {
    // Arrange
    let _hook_guard = query_scan_control_test_guard();
    let cassie = configured_cassie(256 * 1_024);
    let session = cassie.create_session("tester", None);
    seed_primary_key_orders(&cassie, &session);
    let query = PRIMARY_KEY_WITH_RESIDUALS;
    let plan = cassie
        .explain_sql_with_cancellation_converted(
            &session,
            &format!("EXPLAIN ANALYZE {query}"),
            vec![],
            &QueryCancellationHandle::new(),
            |output, _| Ok(serde_json::to_value(output.plan()).expect("serialize plan")),
        )
        .expect("observe the uncanceled lookup path");
    let expected = [[Value::Int64(1)]];
    {
        let control = cassie
            .execute_sql(&session, query, vec![])
            .expect("the uncanceled lookup succeeds");
        assert_eq!(control.rows(), expected);
    }
    let before = cassie.metrics();
    let first_entry = cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    set_query_scan_cancellation_after_entries(Some(1));
    let canceled = cassie.execute_sql(&session, query, vec![]);
    set_query_scan_cancellation_after_entries(None);
    let cancel_entries = cassie.midge.query_scan_entries_for_diagnostics() - first_entry;
    let after_cancel = cassie.metrics();
    let retry = cassie
        .execute_sql(&session, query, vec![])
        .expect("retry the same lookup");
    let after_retry = cassie.metrics();

    // Assert
    assert_eq!(
        plan["analyze"]["source_read"],
        serde_json::json!({"path": "index_candidates", "rows": 1, "storage_mode": "row"}),
        "{plan}"
    );
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(cancel_entries, 1);
    assert_eq!(after_cancel["query"]["current_accounted_memory_bytes"], 0);
    assert_eq!(
        after_cancel["query"]["rows_returned_total"],
        before["query"]["rows_returned_total"]
    );
    assert_eq!(retry.rows(), expected);
    assert_eq!(
        after_retry["read_paths"]["collection_scan_rows"],
        before["read_paths"]["collection_scan_rows"]
    );
    let named = |metrics: &serde_json::Value| {
        metrics["read_paths"]["index_candidate_rows"]
            .as_u64()
            .expect("named counter")
    };
    assert_eq!(named(&after_cancel), named(&before));
    assert_eq!(named(&after_retry) - named(&after_cancel), 1);
}

/// Refs #1859.
#[test]
fn should_release_a_named_primary_key_candidate_refused_under_memory_pressure() {
    // Arrange
    let _hook_guard = query_scan_control_test_guard();
    let budget = 256 * 1_024;
    let cassie = configured_cassie(budget);
    let session = cassie.create_session("tester", None);
    seed_primary_key_orders(&cassie, &session);
    let run = |query_memory_budget_bytes| {
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes,
                ..ExecutionSettings::default()
            },
            Instant::now(),
        );
        let counts = || {
            let paths = cassie.metrics();
            [
                cassie.midge.query_scan_entries_for_diagnostics(),
                paths["read_paths"]["index_candidate_rows"]
                    .as_u64()
                    .expect("named rows"),
                paths["read_paths"]["collection_scan_rows"]
                    .as_u64()
                    .expect("scanned rows"),
            ]
        };
        let before = counts();
        let rows = cassie
            .execute_sql_with_controls(
                &session,
                PRIMARY_KEY_WITH_RESIDUALS,
                vec![],
                ExecutionMode::SimpleQuery,
                &controls,
            )
            .map(|result| result.rows().to_vec());
        let after = counts();
        let work: [u64; 3] = std::array::from_fn(|index| after[index] - before[index]);
        (rows, work, controls.current_query_memory_bytes())
    };
    let ample = run(budget);
    assert_eq!(
        ample.0.as_ref().expect("ample-budget lookup").as_slice(),
        [[Value::Int64(1)]]
    );
    assert_eq!(ample.1[1..], [1, 0]);

    // Act
    // Find the first budget that retains a named ID. The row fetch that follows
    // can need more memory, so full query success is not the boundary under test.
    let (mut below, mut admitted) = (0, budget);
    while admitted - below > 1 {
        let midpoint = below + (admitted - below) / 2;
        if run(midpoint).1[1] == 0 {
            below = midpoint;
        } else {
            admitted = midpoint;
        }
    }
    let refused = run(below);
    let frontier = run(admitted);
    let retry = run(budget);

    // Assert
    assert!(matches!(refused.0, Err(CassieError::ResourceLimit(_))));
    assert_eq!(
        refused.1,
        [1, 0, 0],
        "budget below named retention: {below}"
    );
    assert_eq!(
        frontier.1[1..],
        [1, 0],
        "first named retention budget: {admitted}"
    );
    assert_eq!(retry.0.expect("retry after refusal"), [[Value::Int64(1)]]);
    assert_eq!(retry.1[1..], [1, 0]);
    assert_eq!([ample.2, refused.2, frontier.2, retry.2], [0; 4]);
}

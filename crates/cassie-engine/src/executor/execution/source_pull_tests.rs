//! Bounded executable witnesses for consumer stop, cancellation and ownership.
use crate::app::Cassie;
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::time::Instant;

fn fixture() -> Cassie {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory cursor fixture");
    cassie.startup().expect("startup");
    cassie
}

#[test]
fn should_explain_generated_sources_with_explicit_or_implicit_aliases() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let queries = [
        "SELECT value FROM generate_series(1,40) s(value) WHERE value % 2 = 0 LIMIT 16",
        "SELECT generate_series FROM generate_series(1,40) WHERE generate_series % 2 = 0 LIMIT 16",
    ];
    let expected = (2_i64..=32)
        .step_by(2)
        .map(|value| vec![Value::Int64(value)])
        .collect::<Vec<_>>();

    for sql in queries {
        // Act
        let (result, advances) = super::source_set_function::probe::run(None, || {
            cassie.execute_sql(&session, sql, vec![])
        });
        let diagnostics = generated_explain(&cassie, &session, sql);

        // Assert
        assert_eq!(
            result.expect("ordinary generated page").rows(),
            expected,
            "{sql}"
        );
        assert_eq!(advances, 32, "{sql}");
        assert_explain_labels(&diagnostics, "table_function", "table-function");
    }
}

#[test]
fn should_keep_aliased_values_or_subqueries_on_their_existing_explain_path() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let queries = [
        "SELECT n FROM (VALUES (2), (4)) v(n) LIMIT 1",
        "SELECT n FROM (SELECT n FROM generate_series(1,4) s(n)) d WHERE n > 1 LIMIT 1",
    ];

    for sql in queries {
        // Act
        let result = cassie
            .execute_sql(&session, sql, vec![])
            .expect("ordinary alias result");
        let diagnostics = generated_explain(&cassie, &session, sql);

        // Assert
        assert_eq!(result.rows(), &[vec![Value::Int64(2)]], "{sql}");
        assert_explain_labels(&diagnostics, "unknown", "unsupported-plan-shape");
    }
}

#[test]
fn should_keep_a_zero_limit_generated_source_unopened() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let sql = "SELECT value FROM generate_series(1,40,0) s(value) LIMIT 0";

    // Act
    let (result, advances) =
        super::source_set_function::probe::run(None, || cassie.execute_sql(&session, sql, vec![]));
    let diagnostics = generated_explain(&cassie, &session, sql);

    // Assert
    assert_eq!(
        result
            .expect("zero limit skips even an invalid step")
            .rows(),
        [] as [Vec<Value>; 0]
    );
    assert_eq!(advances, 0);
    assert_explain_labels(&diagnostics, "table_function", "table-function");
}

#[test]
fn should_order_the_complete_generated_input_before_limiting() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let sql =
        "SELECT value FROM pg_catalog.generate_series(1,6) s(value) ORDER BY value DESC LIMIT 2";

    // Act
    let (result, advances) =
        super::source_set_function::probe::run(None, || cassie.execute_sql(&session, sql, vec![]));
    let analyze = cassie
        .explain_sql_with_cancellation_converted(
            &session,
            &format!("EXPLAIN ANALYZE {sql}"),
            vec![],
            &QueryCancellationHandle::new(),
            |output, _| Ok(output.into_parts().1),
        )
        .expect("structured EXPLAIN ANALYZE");

    // Assert
    assert_eq!(
        result.expect("ordered generated page").rows(),
        &[vec![Value::Int64(6)], vec![Value::Int64(5)]]
    );
    assert_eq!(advances, 6);
    assert_eq!(analyze.summary().access_path, "table_function");
    assert_eq!(analyze.diagnostics().access_path_reason, "table-function");
    assert_eq!(analyze.analyze().expect("executed plan").actual_rows, 2);
}

fn generated_explain(
    cassie: &Cassie,
    session: &crate::app::CassieSession,
    sql: &str,
) -> (String, crate::app::QueryExplainPlan) {
    let explanation = format!("EXPLAIN {sql}");
    let text = cassie
        .execute_sql(session, &explanation, vec![])
        .expect("normal text EXPLAIN");
    let [row] = text.rows() else {
        panic!("expected one plan row");
    };
    let [Value::String(line)] = row.as_slice() else {
        panic!("expected one text EXPLAIN column");
    };
    let plan = cassie
        .explain_sql_with_cancellation_converted(
            session,
            &explanation,
            vec![],
            &QueryCancellationHandle::new(),
            |output, _| Ok(output.into_parts().1),
        )
        .expect("normal structured EXPLAIN");
    (line.clone(), plan)
}

fn assert_explain_labels(
    (text, plan): &(String, crate::app::QueryExplainPlan),
    access: &str,
    reason: &str,
) {
    assert!(
        text.split_whitespace()
            .any(|field| field.strip_prefix("access_path=") == Some(access)),
        "{text}"
    );
    assert!(
        text.split_whitespace()
            .any(|field| field.strip_prefix("access_path_reason=") == Some(reason)),
        "{text}"
    );
    assert_eq!(plan.summary().access_path, access);
    assert_eq!(plan.diagnostics().access_path_reason, reason);
}

#[test]
fn should_stop_unnest_given_a_filtered_limit_when_two_rows_satisfy_the_consumer() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
    );

    // Act
    let (result, advances) = super::source_set_function::probe::run(None, || {
        cassie.execute_sql_with_controls(
            &session,
            "SELECT n + 10 FROM unnest(ARRAY[1,2,3,4,5]) s(n) WHERE n > 1 LIMIT 1",
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        )
    });

    // Assert
    let result = result.expect("filtered pull result");
    assert_eq!(result.rows(), &[vec![Value::Int64(12)]]);
    assert_eq!(
        advances, 2,
        "the predicate must consume only its rejected first row and accepted second row"
    );
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_highlight_standalone_snippets_without_advancing_past_limit() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let limits = crate::config::CassieRuntimeLimits {
        query_memory_budget_bytes: 16 * 1024,
        ..Default::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());

    // Act
    let (result, advances) = super::source_set_function::probe::run(None, || {
        cassie.execute_sql_with_controls(
            &session,
            "SELECT snippet(t, 'cat') AS terms, snippet(t, $1, $2) AS exact FROM unnest(ARRAY['cat','dog','bat']) s(t) LIMIT 1",
            vec![Value::String("cat".into()), Value::String("query".into())],
            ExecutionMode::SimpleQuery,
            &controls,
        )
    });

    let zero = cassie.execute_sql(&session,
        "SELECT snippet(t, 'ca*', 'query') FROM (VALUES ('cat')) v(t) CROSS JOIN LATERAL generate_series(1, 3, 0) s(n) LIMIT 0",
        vec![],
    );

    // Assert
    let marked = Value::String("<mark>cat</mark>".into());
    assert_eq!(
        result.expect("one highlighted row").rows(),
        &[vec![marked.clone(), marked]]
    );
    assert_eq!(advances, 1);
    assert_eq!(
        zero.expect("LIMIT 0 never opens the series").rows(),
        &[] as &[Vec<Value>],
    );
}

#[test]
fn should_cancel_unnest_at_advancement_without_retaining_partial_results() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );

    // Act
    let (result, advances) =
        super::source_set_function::probe::run(Some((2, cancellation)), || {
            cassie.execute_sql_with_controls(
                &session,
                "SELECT n FROM unnest(ARRAY[1,2,3,4,5]) s(n)",
                vec![],
                ExecutionMode::SimpleQuery,
                &controls,
            )
        });

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(advances, 2);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(
        cassie
            .execute_sql(&session, "SELECT 1", vec![])
            .expect("connection recovers")
            .rows(),
        &[vec![Value::Int64(1)]]
    );
}

#[test]
fn should_stop_generated_rows_at_the_requested_consumer_limit() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let queries = [
        "SELECT n FROM (SELECT n FROM unnest(ARRAY[1,2,3,4,5]) s(n) WHERE n > 1) d WHERE n < 4 LIMIT 1",
        "SELECT s.n FROM (VALUES (1)) v(k) CROSS JOIN LATERAL unnest(ARRAY[1,2,3,4,5]) s(n) WHERE s.n > v.k LIMIT 1",
        "WITH source AS NOT MATERIALIZED (SELECT n FROM unnest(ARRAY[1,2,3,4,5]) s(n)) SELECT n FROM source WHERE n > 1 LIMIT 1",
        "SELECT n FROM generate_series(1,2147483647) s(n) WHERE n > 1 LIMIT 1",
        "SELECT n FROM (SELECT n FROM generate_series(1,2147483647) s(n) WHERE n > 1) d LIMIT 1",
    ];

    for sql in queries {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits::default(),
            Instant::now(),
        );
        // Act
        let (result, advances) = super::source_set_function::probe::run(None, || {
            cassie.execute_sql_with_controls(
                &session,
                sql,
                vec![],
                ExecutionMode::SimpleQuery,
                &controls,
            )
        });
        // Assert
        let result = result.expect("composed pull result");
        assert_eq!(result.rows(), &[vec![Value::Int64(2)]], "{sql}");
        assert_eq!(advances, 2, "{sql}");
        drop(result);
        assert_eq!(controls.current_query_memory_bytes(), 0, "{sql}");
    }
}

#[test]
fn should_skip_generated_source_invocation_given_zero_limit_at_ordinary_boundaries() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let queries = [
        "SELECT * FROM generate_series(1,3,0) LIMIT 0",
        "SELECT * FROM (SELECT * FROM generate_series(1,3,0) LIMIT 0) s",
        "SELECT * FROM (VALUES(1)) v(k) CROSS JOIN LATERAL generate_series(1,3,0) s(n) LIMIT 0",
    ];

    for sql in queries {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits::default(),
            Instant::now(),
        );
        // Act
        let (result, advances) = super::source_set_function::probe::run(None, || {
            cassie.execute_sql_with_controls(
                &session,
                sql,
                vec![],
                ExecutionMode::SimpleQuery,
                &controls,
            )
        });
        // Assert
        let result = result.expect("zero-limit source remains unopened");
        assert!(result.rows().is_empty(), "{sql}");
        assert_eq!(advances, 0, "{sql}");
        drop(result);
        assert_eq!(controls.current_query_memory_bytes(), 0, "{sql}");
    }
}

#[test]
fn should_resolve_independent_subqueries_once_while_pulling_generated_rows() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for name in ["source_filter_once", "source_projection_once"] {
        cassie
            .execute_sql(
                &session,
                &format!("CREATE SEQUENCE {name} START WITH 1"),
                vec![],
            )
            .expect("sequence fixture");
    }

    // Act
    let filtered = cassie.execute_sql(
        &session,
        "SELECT n FROM generate_series(1,3) s(n) WHERE (SELECT nextval('source_filter_once')) = 1",
        vec![],
    );
    let projected = cassie.execute_sql(&session,"SELECT token FROM (SELECT (SELECT nextval('source_projection_once')) AS token FROM generate_series(1,3) s(n)) d",vec![]);

    // Assert
    assert_eq!(
        filtered.expect("independent source predicate").rows(),
        &[
            vec![Value::Int64(1)],
            vec![Value::Int64(2)],
            vec![Value::Int64(3)]
        ]
    );
    assert_eq!(
        projected.expect("independent derived projection").rows(),
        &[
            vec![Value::Int64(1)],
            vec![Value::Int64(1)],
            vec![Value::Int64(1)]
        ]
    );
    for name in ["source_filter_once", "source_projection_once"] {
        assert_eq!(
            cassie
                .execute_sql(&session, &format!("SELECT nextval('{name}')"), vec![])
                .expect("single evaluation witness")
                .rows(),
            &[vec![Value::Int64(2)]]
        );
    }
}

#[test]
fn should_stop_collection_input_after_a_filtered_lateral_source_satisfies_limit() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE lazy_source_input (id INT, items INT[])",
        "INSERT INTO lazy_source_input VALUES (1,ARRAY[1,2]),(2,ARRAY[1,2]),(3,ARRAY[1,2])",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("collection source fixture");
    }
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
    );

    // Act
    let (result, generated, collection_rows) = super::source_set_function::probe::run_all(
        None,
        || {
            cassie.execute_sql_with_controls(&session,
            "SELECT n FROM lazy_source_input t CROSS JOIN LATERAL unnest(t.items) s(n) WHERE n=2 LIMIT 1",
            vec![],ExecutionMode::SimpleQuery,&controls)
        },
    );

    // Assert
    let result = result.expect("lazy collection consumer");
    assert_eq!(result.rows(), &[vec![Value::Int64(2)]]);
    assert_eq!(generated, 2);
    assert_eq!(
        collection_rows, 1,
        "the consumer must not decode the other collection rows"
    );
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_cancel_each_selected_series_family_at_an_admitted_row_boundary() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let queries = [
        "SELECT * FROM generate_series(1,5)",
        "SELECT * FROM generate_series(1::bigint,5::bigint)",
        "SELECT * FROM generate_series(1.00::numeric,5.00::numeric)",
        "SELECT * FROM generate_series(timestamp '2026-01-01',timestamp '2026-01-05',interval '1 day')",
        "SELECT * FROM generate_series(timestamptz '2026-01-01 00:00:00+00',timestamptz '2026-01-05 00:00:00+00',interval '1 day','UTC')",
    ];

    for sql in queries {
        // Arrange
        let cancellation = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &crate::config::CassieRuntimeLimits::default(),
            Instant::now(),
            cancellation.clone(),
        );
        // Act
        let (result, advances) =
            super::source_set_function::probe::run(Some((2, cancellation)), || {
                cassie.execute_sql_with_controls(
                    &session,
                    sql,
                    vec![],
                    ExecutionMode::SimpleQuery,
                    &controls,
                )
            });
        // Assert
        assert!(matches!(result, Err(CassieError::QueryCanceled)), "{sql}");
        assert_eq!(advances, 2, "{sql}");
        assert_eq!(controls.current_query_memory_bytes(), 0, "{sql}");
        assert_eq!(
            cassie
                .execute_sql(&session, "SELECT 1", vec![])
                .expect("recovery")
                .rows(),
            &[vec![Value::Int64(1)]]
        );
    }
}

#[test]
fn should_keep_collection_row_owners_live_until_the_last_retained_row_is_dropped() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE source_row_owners (id INT, label TEXT)",
        "INSERT INTO source_row_owners VALUES (1,'first'),(2,'second')",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("controlled row fixture");
    }
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let mut stream = crate::executor::scan::projected_scan_stream(
        &cassie,
        Some(&session),
        "source_row_owners",
        &["id".to_owned(), "label".to_owned()],
        None,
        &controls,
    )
    .expect("controlled source")
    .expect("schema-backed transport");

    // Act
    let first = stream
        .next_retained_row()
        .expect("first conversion")
        .expect("first row");
    let second = stream
        .next_retained_row()
        .expect("second conversion")
        .expect("second row");
    drop(stream);

    // Assert
    assert!(first.query_memory().is_some());
    assert!(second.query_memory().is_some());
    assert!(controls.current_query_memory_bytes() > 0);
    drop(first);
    assert!(controls.current_query_memory_bytes() > 0);
    drop(second);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_apply_offset_after_each_volatile_projection_without_overrunning_limit() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let cases = [
        (
            "source_offset_direct",
            "SELECT nextval('source_offset_direct') FROM generate_series(1,3) OFFSET 1 LIMIT 1",
        ),
        (
            "source_offset_outer",
            "SELECT token FROM (SELECT nextval('source_offset_outer') AS token FROM generate_series(1,3)) d OFFSET 1 LIMIT 1",
        ),
        (
            "source_offset_inner",
            "SELECT token FROM (SELECT nextval('source_offset_inner') AS token FROM generate_series(1,3) OFFSET 1 LIMIT 1) d",
        ),
    ];
    for (name, _) in cases {
        cassie
            .execute_sql(
                &session,
                &format!("CREATE SEQUENCE {name} START WITH 1"),
                vec![],
            )
            .expect("projection sequence");
    }

    for (name, sql) in cases {
        // Act
        assert_eq!(
            cassie
                .execute_sql(&session, sql, vec![])
                // Assert
                .expect("offset projection")
                .rows(),
            &[vec![Value::Int64(2)]],
            "{sql}"
        );
        // Observe the next sequence value after pagination.
        assert_eq!(
            cassie
                .execute_sql(&session, &format!("SELECT nextval('{name}')"), vec![])
                // Assert
                .expect("projection count witness")
                .rows(),
            &[vec![Value::Int64(3)]],
            "{sql}"
        );
    }
}

#[test]
fn should_apply_source_pagination_to_each_existing_expanded_projection_row() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let sql =
        r#"SELECT json_object_keys('{"a":1,"b":2}') FROM generate_series(1,1) OFFSET 1 LIMIT 1"#;

    // Act
    let result = cassie.execute_sql(&session, sql, vec![]);

    // Assert
    assert_eq!(
        result.expect("existing key projection pagination").rows(),
        &[vec![Value::String("b".to_owned())]]
    );
}

#[test]
fn should_preserve_object_key_expansion_in_outer_with_nested_pull_cursors() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for (sql, expected) in [
        (
            r#"SELECT json_object_keys('{"a":1,"b":2}') AS k FROM generate_series(1,2) OFFSET 1 LIMIT 2"#,
            vec![
                vec![Value::String("b".into())],
                vec![Value::String("a".into())],
            ],
        ),
        (
            r#"SELECT d.k FROM (SELECT json_object_keys('{"a":1,"b":2}') AS k FROM generate_series(1,2)) d OFFSET 1 LIMIT 2"#,
            vec![
                vec![Value::String("b".into())],
                vec![Value::String("a".into())],
            ],
        ),
        (
            "SELECT json_object_keys('{}') AS k FROM generate_series(1,2)",
            Vec::new(),
        ),
    ] {
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits::default(),
            Instant::now(),
        );
        // Act
        let result = cassie
            .execute_sql_with_controls(&session, sql, vec![], ExecutionMode::SimpleQuery, &controls)
            .expect("pull result");
        // Assert
        assert_eq!(result.rows(), expected, "{sql}");
        drop(result);
        assert_eq!(controls.current_query_memory_bytes(), 0, "{sql}");
    }
}

#[test]
fn should_release_pull_owners_when_canceled_during_actual_object_key_pull_move() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for sql in [
        r#"SELECT json_object_keys('{"a":1,"b":2}') AS k FROM generate_series(1,2)"#,
        r#"SELECT d.k FROM (SELECT json_object_keys('{"a":1,"b":2}') AS k FROM generate_series(1,2)) d"#,
    ] {
        let cancel = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &crate::config::CassieRuntimeLimits::default(),
            Instant::now(),
            cancel.clone(),
        );
        crate::executor::projection::cancel_object_key_expansion_once(cancel.clone(), 10);
        // Act
        let result = cassie.execute_sql_with_controls(
            &session,
            sql,
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        );
        // Assert
        assert!(cancel.is_canceled(), "{sql}");
        assert!(result.is_err(), "{sql}");
        assert_eq!(controls.current_query_memory_bytes(), 0, "{sql}");
    }
}

#[test]
fn should_release_pull_resources_when_object_key_projection_fails() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
    );
    // Act
    let result = cassie.execute_sql_with_controls(
        &session,
        "SELECT json_object_keys('1') FROM generate_series(1,2)",
        vec![],
        ExecutionMode::SimpleQuery,
        &controls,
    );
    // Assert
    assert!(result.is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_enforce_measured_pull_expansion_peak_with_release_on_failure() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    let sql = r#"SELECT json_object_keys('{"a":1,"b":2}') AS k FROM generate_series(1,2) OFFSET 1 LIMIT 2"#;
    let generous = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
    );
    let result = cassie
        .execute_sql_with_controls(&session, sql, vec![], ExecutionMode::SimpleQuery, &generous)
        .expect("baseline");
    let peak = generous.peak_query_memory_bytes();
    drop(result);
    // Assert
    assert_eq!(generous.current_query_memory_bytes(), 0);
    // Act / Assert
    for (budget, succeeds) in [(peak, true), (peak - 1, false)] {
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                query_timeout_ms: 0,
                ..crate::config::CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let result = cassie.execute_sql_with_controls(
            &session,
            sql,
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        );
        assert_eq!(result.is_ok(), succeeds);
        drop(result);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_stop_filtering_joined_rows_when_the_statement_is_canceled() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeConfig::default().limits,
        Instant::now(),
        cancellation.clone(),
    );
    let row = crate::executor::batch::BatchRow::new(vec![("n".into(), Value::Int64(1))]);
    let statement = crate::sql::parse_statement("SELECT n FROM t WHERE n / 0 = 1").expect("query");
    let crate::sql::ast::QueryStatement::Select(select) = statement.statement else {
        panic!("expected a SELECT");
    };
    cancellation.cancel();

    // Act
    let result = super::apply_filter_phase(
        vec![vec![row]],
        select.filter.as_ref(),
        &[],
        None,
        &std::collections::HashMap::new(),
        None,
        &controls,
    );

    // Assert
    let error = result.expect_err("a canceled statement evaluates no row");
    assert!(error.to_string().contains("query canceled"), "{error}");
}

fn unnest_join_fixture() -> Cassie {
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE keyed (id INTEGER PRIMARY KEY)",
        "CREATE TABLE plain (id INTEGER)",
        "INSERT INTO keyed VALUES (1), (2), (3), (4), (5), (6)",
        "INSERT INTO plain VALUES (1), (2), (3), (4), (5), (6), (2)",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("join fixture");
    }
    cassie
}

fn index_seeks(cassie: &Cassie) -> u64 {
    cassie.metrics()["read_paths"]["index_seek_scans"]
        .as_u64()
        .expect("index counter")
}

/// Refs #2042.
#[test]
fn should_bound_unnest_join_reads_given_duplicate_keys_when_joining_tables() {
    // Arrange
    let cassie = unnest_join_fixture();
    let session = cassie.create_session("tester", None);
    let queries = ["keyed", "plain"].map(|table| format!(
        "SELECT k.pos, t.id FROM unnest(ARRAY[2, NULL, 2, 9, 4]) WITH ORDINALITY k(id, pos) LEFT JOIN {table} t ON t.id = k.id"
    ));
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeConfig::default().limits, Instant::now());

    // Act
    let measure = |sql: &str| {
        let before = index_seeks(&cassie);
        let (result, generated, decoded, indexed) =
            super::source_set_function::probe::run_join(|| {
                cassie.execute_sql_with_controls(
                    &session,
                    sql,
                    vec![],
                    ExecutionMode::SimpleQuery,
                    &controls,
                )
            });
        let rows = result.expect("joined rows").rows().to_vec();
        (
            rows,
            generated,
            decoded,
            indexed,
            index_seeks(&cassie) - before,
        )
    };
    let observations = queries.each_ref().map(String::as_str).map(measure);
    cassie
        .execute_sql(
            &session,
            "INSERT INTO keyed SELECT n FROM generate_series(10, 100) s(n)",
            vec![],
        )
        .expect("grow the indexed table without adding key 9");
    let grown = measure(&queries[0]);

    // Assert
    let row = |position, id| vec![Value::Int64(position), id];
    let expected = vec![
        row(1, Value::Int64(2)),
        row(2, Value::Null),
        row(3, Value::Int64(2)),
        row(4, Value::Null),
        row(5, Value::Int64(4)),
    ];
    let mut duplicates = expected.clone();
    duplicates.insert(1, row(1, Value::Int64(2)));
    duplicates.insert(4, row(3, Value::Int64(2)));
    assert_eq!(observations[0], (expected, 5, 0, 3, 4));
    assert_eq!(observations[1], (duplicates, 5, 7, 0, 0));
    assert_eq!(grown, observations[0]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2042.
#[test]
fn should_stop_unnest_join_reads_given_a_limit_when_the_first_key_matches() {
    // Arrange
    let cassie = unnest_join_fixture();
    let session = cassie.create_session("tester", None);
    let before = index_seeks(&cassie);
    let sql = "SELECT t.id FROM unnest(ARRAY[4, 2, 1]) k(id) JOIN keyed t ON k.id = t.id LIMIT 1";

    // Act
    let (result, generated, decoded, indexed) =
        super::source_set_function::probe::run_join(|| cassie.execute_sql(&session, sql, vec![]));

    // Assert
    assert_eq!(result.expect("first hit").rows(), &[vec![Value::Int64(4)]]);
    assert_eq!(generated, 1);
    assert_eq!(decoded, 0);
    assert_eq!(indexed, 1);
    assert_eq!(index_seeks(&cassie) - before, 1);
}

/// Refs #2042.
#[test]
fn should_stop_unindexed_unnest_join_given_bound_keys_when_one_row_is_requested() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE demand (id INTEGER)",
        "INSERT INTO demand VALUES (2), (2), (2)",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("join fixture");
    }
    let keys = crate::types::SqlArray::from_elements(vec![Value::Int64(2), Value::Int64(3)])
        .expect("bound array");
    let sql = "SELECT t.id FROM unnest($1::bigint[]) k(id) JOIN demand t ON t.id = k.id LIMIT 1";

    // Act
    let (result, generated, decoded, indexed) = super::source_set_function::probe::run_join(|| {
        cassie.execute_sql(&session, sql, vec![Value::Array(keys)])
    });

    // Assert
    assert_eq!(result.expect("first hit").rows(), &[vec![Value::Int64(2)]]);
    assert_eq!((generated, decoded, indexed), (1, 1, 0));
}

/// Refs #2042.
#[test]
fn should_project_only_demanded_fields_given_wide_rows_when_unnest_probes_a_key() {
    // Arrange
    let cassie = fixture();
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE wide_keys (id INT PRIMARY KEY, unused TEXT) USING heap",
        "INSERT INTO wide_keys VALUES (1, repeat('x', 65536))",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("wide fixture");
    }
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: 256 * 1024,
            ..crate::config::CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let before = index_seeks(&cassie);

    // Act
    let ((result, fields), generated, decoded, indexed) =
        super::source_set_function::probe::run_join(|| {
            let result = cassie.execute_sql_with_controls(
                &session,
                "SELECT t.id FROM unnest(ARRAY[1, 1, 1, 1]) k(id) JOIN wide_keys t ON t.id = k.id",
                vec![],
                ExecutionMode::SimpleQuery,
                &controls,
            );
            (result, super::source_set_function::probe::document_fields())
        });

    // Assert
    let rows = result.expect("project only the integer key");
    assert_eq!(rows.rows(), vec![vec![Value::Int64(1)]; 4]);
    assert_eq!((generated, decoded, indexed), (4, 0, 4));
    assert_eq!(fields, 4, "one decoded field per indexed row");
    assert_eq!(index_seeks(&cassie) - before, 4);
    drop(rows);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2042.
#[test]
fn should_evaluate_correlated_predicates_given_unnest_join_candidates() {
    // Arrange
    let cassie = unnest_join_fixture();
    let session = cassie.create_session("tester", None);
    let sql = "SELECT k.id, t.id FROM unnest(ARRAY[2, 4]) k(id) LEFT JOIN keyed t \
        ON t.id = k.id AND EXISTS (SELECT 1 FROM plain p WHERE p.id = k.id AND p.id = 2)";

    // Act
    let rows = cassie.execute_sql(&session, sql, vec![]);

    // Assert
    assert_eq!(
        rows.expect("correlated join").rows(),
        &[
            vec![Value::Int64(2), Value::Int64(2)],
            vec![Value::Int64(4), Value::Null],
        ]
    );
}

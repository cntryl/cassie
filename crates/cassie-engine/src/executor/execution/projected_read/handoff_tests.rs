//! Fresh owned projection backing across the specialized finalizer handoff.
use super::*;
use std::sync::Arc;

mod controls;

#[test]
fn should_retain_wide_rich_projection_backing_after_specialized_handoff() {
    // Arrange
    let path =
        std::env::temp_dir().join(format!("cassie-projected-handoff-{}", uuid::Uuid::new_v4()));
    let cassie = Cassie::new_with_data_dir(&path).expect("fixture");
    let statement = crate::sql::parse_statement(
        "WITH c AS (SELECT CAST(1 AS BIGINT) AS n) SELECT n FROM c ORDER BY n",
    )
    .expect("SQL");
    let mut plan =
        super::super::build_logical_plan_in_session(&cassie, None, &statement).expect("bound plan");
    plan.projection = (0..17)
        .map(|index| SelectItem::Column {
            name: "n".into(),
            alias: Some(format!("x{index}")),
        })
        .collect();
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: 4 * 1024 * 1024,
            ..crate::config::CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let row = BatchRow::new(vec![("n".into(), Value::String("s".repeat(65_536)))]);
    let parent = Arc::new(
        controls
            .reserve_query_memory(row.unleased_body_bytes().expect("body"))
            .expect("parent"),
    );
    let row = row
        .with_query_memory(Some(Arc::clone(&parent)))
        .retain_operator_memory(&controls, Arc::clone(&parent))
        .expect("prior operator");
    let functions = HashMap::new();
    let batches = vec![vec![row]];

    // Act
    let mut output = finalize_projected_filtered_read(
        ProjectedReadFinalization {
            cassie: &cassie,
            session: None,
            plan: &plan,
            user_functions: &functions,
            params: &[],
            controls: &controls,
            apply_filter: false,
            apply_sort: true,
            index_usage: None,
        },
        batches,
    )
    .expect("selected finalization");
    drop(parent);
    let row = output.pop().expect("output");
    let query = row.query_memory();
    let operator = row.operator_memory();
    let row = row.with_query_memory(None).with_operator_memory(None);
    let actual = row.unleased_body_bytes().expect("actual returned backing");
    let row = row.with_query_memory(query).with_operator_memory(operator);
    let retained = controls.current_query_memory_bytes();

    // Assert
    assert_eq!(row.entries().len(), 17);
    assert!(
        row.entries()
            .iter()
            .all(|(_, value)| value == &Value::String("s".repeat(65_536)))
    );
    assert!(
        retained >= actual,
        "retained {retained} < actual returned backing {actual}"
    );
    drop(row);
    drop(output);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    drop(cassie);
    std::fs::remove_dir_all(path).expect("strict cleanup");
}

fn collection_handoff(use_breakdown: bool) {
    let path = std::env::temp_dir().join(format!("cassie-projected-text-{}", uuid::Uuid::new_v4()));
    let cassie = Cassie::new_with_data_dir(&path).expect("fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, "CREATE TABLE projected_handoff (n TEXT)", vec![])
        .expect("table");
    cassie
        .midge
        .put_fresh_documents(
            "projected_handoff",
            vec![(
                Some("one".into()),
                serde_json::json!({"n": "s".repeat(65_536)}),
            )],
        )
        .expect("seed");
    let columns = (0..17)
        .map(|index| format!("n AS x{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {columns} FROM projected_handoff ORDER BY n");
    let public = cassie
        .execute_sql(&session, &sql, vec![])
        .expect("public ordinary TEXT query");
    assert_eq!(public.rows().len(), 1);
    assert_eq!(public.rows()[0].len(), 17);
    assert!(public.columns().iter().all(|column| column.type_oid == 25));
    drop(public);
    let statement = crate::sql::parse_statement(&sql).expect("SQL");
    let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
        .expect("ordinary TEXT plan");
    let controls = QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: 4 * 1024 * 1024,
            ..crate::config::CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let functions = HashMap::new();
    let mut output = if use_breakdown {
        execute_projected_filtered_read_with_breakdown(
            &cassie,
            Some(&session),
            &plan,
            &functions,
            &[],
            &controls,
        )
        .expect("breakdown read")
        .expect("selected path")
        .0
    } else {
        execute_projected_filtered_read(&cassie, Some(&session), &plan, &functions, &[], &controls)
            .expect("ordinary read")
            .expect("selected path")
    };
    let row = output.pop().expect("output");
    let query = row.query_memory();
    let operator = row.operator_memory();
    let row = row.with_query_memory(None).with_operator_memory(None);
    let actual = row.unleased_body_bytes().expect("actual returned body");
    let row = row.with_query_memory(query).with_operator_memory(operator);
    assert_eq!(row.entries().len(), 17);
    assert!(
        row.entries()
            .iter()
            .all(|(_, value)| value == &Value::String("s".repeat(65_536)))
    );
    // Existing ScalarBacked TEXT projection omits the ARRAY-only descriptor carrier.
    assert_eq!(row.data_types(), []);
    let retained = controls.current_query_memory_bytes();
    assert!(
        retained >= actual,
        "breakdown={use_breakdown} retained {retained} < actual returned backing {actual}"
    );
    drop(row);
    drop(output);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    drop(session);
    drop(cassie);
    std::fs::remove_dir_all(path).expect("strict cleanup");
}

#[test]
fn should_retain_ordinary_text_projection_backing_after_selected_read() {
    // Arrange
    let use_breakdown = false;
    // Act
    // Assert
    collection_handoff(use_breakdown);
}

#[test]
fn should_retain_ordinary_text_projection_backing_after_breakdown_read() {
    // Arrange
    let use_breakdown = true;
    // Act
    // Assert
    collection_handoff(use_breakdown);
}

#[test]
fn should_preserve_unpromoted_scalar_expression_projection_values() {
    // Arrange
    let path =
        std::env::temp_dir().join(format!("cassie-scalar-projection-{}", uuid::Uuid::new_v4()));
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.query_timeout_ms = 120_000;
    let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, "CREATE TABLE scalar_projection (n TEXT)", vec![])
        .expect("table");
    cassie
        .midge
        .put_fresh_documents(
            "scalar_projection",
            vec![(
                Some("one".into()),
                serde_json::json!({"n": "s".repeat(65_536)}),
            )],
        )
        .expect("seed");
    let literal = "t".repeat(524_288);
    let sql = format!("SELECT concat(n, '{literal}') AS x FROM scalar_projection ORDER BY n");
    // Act
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cassie.execute_sql(&session, &sql, vec![])
    }));
    drop(session);
    drop(cassie);
    std::fs::remove_dir_all(path).expect("strict cleanup");
    // Assert
    let result = result
        .expect("unpromoted scalar expression must preserve SQL errors instead of panic")
        .expect("existing scalar CONCAT query");
    assert_eq!(
        result.rows(),
        vec![vec![Value::String(format!(
            "{}{literal}",
            "s".repeat(65_536)
        ))]]
    );
    assert_eq!(result.columns()[0].type_oid, 25);
}

#[test]
fn should_sort_wide_projected_rows_within_the_query_budget() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE ordered_projection_budget (sort_key BIGINT, keep BOOLEAN, payload TEXT)",
            vec![],
        )
        .expect("table");
    let rows = [
        ("a", Some(10), true),
        ("b", Some(30), true),
        ("c", Some(20), true),
        ("d", None, true),
        ("e", Some(100), false),
    ];
    cassie
        .midge
        .put_fresh_documents(
            "ordered_projection_budget",
            rows.into_iter()
                .map(|(marker, sort_key, keep)| {
                    (
                        Some(marker.to_owned()),
                        serde_json::json!({
                            "sort_key": sort_key,
                            "keep": keep,
                            "payload": marker.repeat(48 * 1024),
                        }),
                    )
                })
                .collect(),
        )
        .expect("seed wide rows");
    let statement = crate::sql::parse_statement(concat!(
        "SELECT payload FROM ordered_projection_budget WHERE keep = TRUE ",
        "ORDER BY sort_key DESC NULLS LAST",
    ))
    .expect("statement");
    let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
        .expect("plan");
    // Four 48 KiB surviving bodies. The budget admits the input, sort and
    // output overlap without admitting a duplicate full batch on top.
    let limits = crate::config::CassieRuntimeLimits {
        query_memory_budget_bytes: 864 * 1024,
        ..crate::config::CassieRuntimeLimits::default()
    };
    let functions = HashMap::new();

    for profiled in [false, true] {
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());

        // Act
        let result = if profiled {
            execute_projected_filtered_read_with_breakdown(
                &cassie,
                Some(&session),
                &plan,
                &functions,
                &[],
                &controls,
            )
            .map(|result| result.map(|(rows, _)| rows))
        } else {
            execute_projected_filtered_read(
                &cassie,
                Some(&session),
                &plan,
                &functions,
                &[],
                &controls,
            )
        };

        // Assert
        let result = result.unwrap_or_else(|error| panic!("profiled={profiled}: {error}"));
        let output = result.expect("projected read path");
        assert_eq!(output.len(), 4);
        for (row, marker) in output.iter().zip(["b", "c", "a", "d"]) {
            assert_eq!(
                row.get("payload"),
                Some(&Value::String(marker.repeat(48 * 1024)))
            );
        }
        assert!(controls.current_query_memory_bytes() >= 4 * 48 * 1024);
        drop(output);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

fn selective_sort_budget_fixture() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 256 * 1024;
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            concat!(
                "CREATE TABLE selective_sort_budget ",
                "(marker BIGINT, sort_key BIGINT, keep BOOLEAN, payload TEXT)",
            ),
            vec![],
        )
        .expect("table");
    cassie
        .midge
        .put_fresh_documents(
            "selective_sort_budget",
            (0..20)
                .map(|marker| {
                    (
                        Some(format!("row-{marker:02}")),
                        serde_json::json!({
                            "marker": marker,
                            "sort_key": (marker != 17).then_some(marker),
                            "keep": (marker != 16).then_some(marker >= 17),
                            "payload": "p".repeat(16 * 1024),
                        }),
                    )
                })
                .collect(),
        )
        .expect("seed wide rows with late matches");
    (cassie, session)
}

#[test]
fn should_admit_only_matching_rows_to_a_selective_ordered_projection() {
    // Arrange
    let (cassie, session) = selective_sort_budget_fixture();
    let cases = [
        ("keep OR marker < 0", "", &[19, 18, 17][..]),
        ("keep OR marker < 0", " LIMIT 2 OFFSET 1", &[18, 17][..]),
        (
            "marker >= 17 AND marker < 20",
            " LIMIT 2 OFFSET 1",
            &[18, 17][..],
        ),
    ];

    for (predicate, pagination, expected) in cases {
        let sql = format!(
            concat!(
                "SELECT marker, payload FROM selective_sort_budget WHERE {} ",
                "ORDER BY sort_key DESC NULLS LAST, marker{}",
            ),
            predicate, pagination
        );
        let ordinary_controls =
            QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
        let profiled_controls =
            QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
        let statement = crate::sql::parse_statement(&sql).expect("statement");
        let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
            .expect("plan");
        let before = cassie.runtime.snapshot();

        // Act
        let ordinary = cassie
            .execute_sql_with_controls(
                &session,
                &sql,
                vec![],
                cassie_runtime::cache::ExecutionMode::SimpleQuery,
                &ordinary_controls,
            )
            .expect("bounded ordinary query");
        let (profiled, _) = execute_projected_filtered_read_with_breakdown(
            &cassie,
            Some(&session),
            &plan,
            &HashMap::new(),
            &[],
            &profiled_controls,
        )
        .expect("bounded profiled query")
        .expect("projected path");

        // Assert
        let after = cassie.runtime.snapshot();
        assert_eq!(
            (
                after.parallel_scans.fallback_scans - before.parallel_scans.fallback_scans,
                after.read_paths.collection_scan_rows - before.read_paths.collection_scan_rows,
            ),
            (2, 40)
        );
        assert_eq!(ordinary.rows().len(), expected.len());
        assert_eq!(profiled.len(), expected.len());
        let payload = Value::String("p".repeat(16 * 1024));
        for (index, &marker) in expected.iter().enumerate() {
            assert_eq!(
                ordinary.rows()[index],
                [Value::Int64(marker), payload.clone()]
            );
            assert_eq!(profiled[index].get("marker"), Some(&Value::Int64(marker)));
            assert_eq!(profiled[index].get("payload"), Some(&payload));
        }
        drop(ordinary);
        drop(profiled);
        assert_eq!(ordinary_controls.current_query_memory_bytes(), 0);
        assert_eq!(profiled_controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_keep_only_the_ordered_window_of_a_dense_rowstore_read() {
    // Arrange
    let (cassie, session) = selective_sort_budget_fixture();
    let cases = [
        (
            "WHERE marker >= 0 ORDER BY sort_key DESC NULLS LAST, marker ASC",
            [18, 16],
        ),
        ("ORDER BY sort_key DESC NULLS LAST, marker ASC", [18, 16]),
        (
            "WHERE marker >= 0 ORDER BY keep DESC NULLS LAST, keep ASC",
            [18, 19],
        ),
    ];
    let limits = cassie.runtime.limits();

    for (order, expected) in cases {
        let sql =
            format!("SELECT marker, payload FROM selective_sort_budget {order} LIMIT 2 OFFSET 1");
        let ordinary_controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let profiled_controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let statement = crate::sql::parse_statement(&sql).expect("statement");
        let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
            .expect("plan");
        let before = cassie.runtime.snapshot().read_paths;

        // Act
        let ordinary = cassie
            .execute_sql_with_controls(
                &session,
                &sql,
                vec![],
                cassie_runtime::cache::ExecutionMode::SimpleQuery,
                &ordinary_controls,
            )
            .expect("bounded ordinary top-k");
        let (profiled, _) = execute_projected_filtered_read_with_breakdown(
            &cassie,
            Some(&session),
            &plan,
            &HashMap::new(),
            &[],
            &profiled_controls,
        )
        .expect("bounded profiled top-k")
        .expect("projected path");

        // Assert
        let after = cassie.runtime.snapshot().read_paths;
        assert_eq!(after.collection_scan_rows - before.collection_scan_rows, 40);
        assert_eq!(after.heap_top_k_scans - before.heap_top_k_scans, 2);
        assert_eq!(ordinary.rows().len(), expected.len());
        assert_eq!(profiled.len(), expected.len());
        let payload = Value::String("p".repeat(16 * 1024));
        for (index, marker) in expected.into_iter().enumerate() {
            assert_eq!(
                ordinary.rows()[index],
                [Value::Int64(marker), payload.clone()]
            );
            assert_eq!(profiled[index].get("marker"), Some(&Value::Int64(marker)));
            assert_eq!(profiled[index].get("payload"), Some(&payload));
        }
        let payload_bytes = expected.len() * 16 * 1024;
        assert!(ordinary_controls.current_query_memory_bytes() >= payload_bytes);
        assert!(profiled_controls.current_query_memory_bytes() >= payload_bytes);
        drop(ordinary);
        drop(profiled);
        assert_eq!(ordinary_controls.current_query_memory_bytes(), 0);
        assert_eq!(profiled_controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_release_rejected_ordered_window_on_the_same_session() {
    // Arrange
    let (cassie, session) = selective_sort_budget_fixture();
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());

    // Act
    let rejected = cassie.execute_sql_with_controls(
        &session,
        concat!(
            "SELECT marker, payload FROM selective_sort_budget WHERE marker >= 0 ",
            "ORDER BY sort_key DESC NULLS LAST, marker ASC LIMIT 20",
        ),
        vec![],
        cassie_runtime::cache::ExecutionMode::SimpleQuery,
        &controls,
    );
    let next = cassie
        .execute_sql(&session, "SELECT 42", vec![])
        .expect("same session remains available");

    // Assert
    assert!(matches!(
        rejected,
        Err(crate::app::CassieError::ResourceLimit(_))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(next.rows(), &[vec![Value::Int64(42)]]);
}

#[test]
fn should_fall_back_for_text_order_without_admitting_a_full_schema_clone() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
        .expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let unused_fields = (0..144)
        .map(|index| format!("{}_unused_{index:03} BIGINT", "padding".repeat(7)))
        .collect::<Vec<_>>()
        .join(", ");
    cassie
        .execute_sql(
            &session,
            &format!(
                r#"CREATE TABLE wide_order_fallback (marker BIGINT, "Order Key" TEXT, {unused_fields})"#
            ),
            vec![],
        )
        .expect("wide table");
    cassie
        .midge
        .put_fresh_documents(
            "wide_order_fallback",
            vec![
                (
                    Some("first".into()),
                    serde_json::json!({"marker": 1, "Order Key": "z"}),
                ),
                (
                    Some("second".into()),
                    serde_json::json!({"marker": 2, "Order Key": "a"}),
                ),
            ],
        )
        .expect("seed narrow rows");
    let statement = crate::sql::parse_statement(
        r#"SELECT marker FROM wide_order_fallback WHERE marker >= 0 ORDER BY "Order Key" LIMIT 1"#,
    )
    .expect("statement");
    let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
        .expect("plan");
    let limits = crate::config::CassieRuntimeLimits {
        query_memory_budget_bytes: 16 * 1024,
        ..cassie.runtime.limits()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let schema_probe = QueryExecutionControls::from_limits(&limits, Instant::now());
    let collection = crate::sql::physical_collection(&plan.source).expect("table source");
    let functions = HashMap::new();

    // Act
    let speculative_clone = cassie
        .catalog
        .clone_schema_with_controls(collection, &schema_probe);
    let (rows, _) = execute_projected_filtered_read_with_breakdown(
        &cassie,
        Some(&session),
        &plan,
        &functions,
        &[],
        &controls,
    )
    .expect("unsupported order shortcut keeps its small legacy read")
    .expect("projected path");

    // Assert
    assert!(matches!(
        speculative_clone,
        Err(crate::app::CassieError::ResourceLimit(_))
    ));
    assert_eq!(schema_probe.current_query_memory_bytes(), 0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("marker"), Some(&Value::Int64(2)));
    drop(rows);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_admit_physical_backing_for_a_streamed_projection() {
    // Arrange
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            concat!(
                "CREATE TABLE top_k_projection_backing ",
                "(id BIGINT PRIMARY KEY, worker BIGINT NOT NULL, rank BIGINT NOT NULL, payload TEXT NOT NULL)"
            ),
            vec![],
        )
        .expect("table");
    let payload = Value::String("x".repeat(1024));
    for id in 1..=12 {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO top_k_projection_backing (id, worker, rank, payload) VALUES ($1, $2, $3, $4)",
                vec![Value::Int64(id), Value::Int64(id % 3), Value::Int64(id), payload.clone()],
            )
            .expect("seed row");
    }
    let sql = concat!(
        "SELECT rank, payload FROM top_k_projection_backing WHERE worker > 0 AND rank > 0 ",
        "ORDER BY rank DESC, id ASC LIMIT 6 OFFSET 1",
    );
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    let statement = crate::sql::parse_statement(sql).expect("statement");
    let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
        .expect("plan");
    let functions = HashMap::new();

    // Act
    let (rows, _) = execute_projected_filtered_read_with_breakdown(
        &cassie,
        Some(&session),
        &plan,
        &functions,
        &[],
        &controls,
    )
    .expect("prepared top-k projection fits")
    .expect("projected read");

    // Assert
    let expected = [10, 8, 7, 5, 4, 2];
    assert_eq!(rows.len(), expected.len());
    for (row, rank) in rows.iter().zip(expected) {
        assert_eq!(row.get("rank"), Some(&Value::Int64(rank)));
        assert_eq!(row.get("payload"), Some(&payload));
    }
    let retained = rows
        .iter()
        .map(|row| row.owned_body_bytes().expect("owned output body"))
        .sum::<usize>()
        + rows.capacity() * std::mem::size_of::<BatchRow>();
    assert!(controls.current_query_memory_bytes() >= retained);
    drop(rows);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

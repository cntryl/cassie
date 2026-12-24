use std::collections::HashMap;
use std::time::Instant;

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::{ColumnName, DataType};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::request::ExplainPhase;

use super::test_support::reserve_join_rows;
use super::{
    batch, execute_lateral_join, execute_loaded_join, finish_retained_join, BatchRow, BinaryOp,
    Expr, JoinExecutionSpec, JoinKind, JoinRowsSpec, QuerySource, SourceExecutionEnv, Value,
};

#[test]
fn should_report_typed_outer_join_work_with_all_null_build_keys() {
    // Arrange
    for (kind, budget, expected_probe, expected_output) in [
        (JoinKind::Inner, 1, 3, 0),
        (JoinKind::Left, 1, 1, 1),
        (JoinKind::Left, 3, 3, 3),
    ] {
        with_fixture(true, |env| {
            let typed_row = |side: &str| {
                BatchRow::new(vec![(format!("{side}.key").into(), Value::Null)])
                    .with_optional_data_types(Some(std::sync::Arc::new(vec![DataType::BigInt])))
            };
            let left = [typed_row("left"), typed_row("left"), typed_row("left")];
            let right = [typed_row("right"), typed_row("right"), typed_row("right")];
            let templates = (typed_row("left"), typed_row("right"));
            let on = equality();
            let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
            let mut spec = rows_spec(kind, &on, &left, &right, &templates);
            spec.row_budget = Some(budget);

            // Act
            let joined = execute_loaded_join(
                env,
                spec,
                &["left.key".to_owned()],
                &["right.key".to_owned()],
            )
            .expect("typed NULL keys do not match");
            let (batches, _) = finish_retained_join(env, joined).expect("typed completion");

            // Assert
            let joins = env.cassie.runtime.snapshot().joins;
            assert_eq!(joins.last_strategy, "typed_hash");
            assert_eq!(joins.left_input_rows_total, 3);
            assert_eq!(joins.right_input_rows_total, 3);
            assert_eq!(joins.vectorized_build_rows_total, 0);
            assert_eq!(joins.vectorized_probe_rows_total, expected_probe);
            assert_eq!(joins.matched_rows_total, 0);
            assert_eq!(joins.output_rows_total, expected_output);
            assert_eq!(
                batches.iter().map(Vec::len).sum::<usize>() as u64,
                expected_output
            );
            assert!(batches
                .iter()
                .flatten()
                .all(|row| row.get("right.key") == Some(&Value::Null)));
            drop(batches);
            drop(input);
        });
    }
}

#[test]
fn should_count_typed_probe_work_at_selected_output_boundaries() {
    // Arrange
    for (budget, expected_probe, expected_output) in [(1, 3, 1), (2, 3, 2), (3, 4, 2)] {
        with_fixture(true, |env| {
            let typed_row = |side: &str, key| {
                BatchRow::new(vec![(format!("{side}.key").into(), key)])
                    .with_optional_data_types(Some(std::sync::Arc::new(vec![DataType::BigInt])))
            };
            let left = [
                typed_row("left", Value::Null),
                typed_row("left", Value::Int64(2)),
                typed_row("left", Value::Int64(1)),
                typed_row("left", Value::Int64(3)),
            ];
            let right = [
                typed_row("right", Value::Int64(1)),
                typed_row("right", Value::Int64(1)),
                typed_row("right", Value::Null),
            ];
            let templates = templates();
            let on = equality();
            let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
            let mut spec = rows_spec(JoinKind::Inner, &on, &left, &right, &templates);
            spec.row_budget = Some(budget);

            // Act
            let joined = execute_loaded_join(
                env,
                spec,
                &["left.key".to_owned()],
                &["right.key".to_owned()],
            )
            .expect("typed join with unmatched prefix and tail");
            let (batches, _) = finish_retained_join(env, joined).expect("typed completion");

            // Assert
            let joins = env.cassie.runtime.snapshot().joins;
            assert_eq!(joins.last_strategy, "typed_hash");
            assert_eq!(joins.left_input_rows_total, 4);
            assert_eq!(joins.right_input_rows_total, 3);
            assert_eq!(joins.vectorized_build_rows_total, 2);
            assert_eq!(joins.vectorized_probe_rows_total, expected_probe);
            assert_eq!(joins.output_rows_total, expected_output);
            assert_eq!(joins.matched_rows_total, expected_output);
            assert_eq!(
                batches.iter().map(Vec::len).sum::<usize>() as u64,
                expected_output
            );
            assert!(batches
                .iter()
                .flatten()
                .all(|row| row.get("left.key") == Some(&Value::Int64(1))));
            drop(batches);
            drop(input);
        });
    }
}

#[test]
fn should_separate_typed_join_loaded_inputs_from_capped_kernel_work() {
    // Arrange
    with_fixture(true, |env| {
        let typed_row = |side: &str, key, payload: &str| {
            BatchRow::new(vec![
                (format!("{side}.key").into(), key),
                (
                    format!("{side}.payload").into(),
                    Value::String(payload.to_owned()),
                ),
            ])
            .with_optional_data_types(Some(std::sync::Arc::new(vec![
                DataType::BigInt,
                DataType::Text,
            ])))
        };
        let left = [
            typed_row("left", Value::Int64(1), "l1"),
            typed_row("left", Value::Int64(2), "l2"),
            typed_row("left", Value::Null, "ln"),
        ];
        let right = [
            typed_row("right", Value::Int64(1), "r1"),
            typed_row("right", Value::Int64(1), "r2"),
            typed_row("right", Value::Null, "rn"),
        ];
        let templates = templates();
        let on = equality();
        let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
        let mut spec = rows_spec(JoinKind::Inner, &on, &left, &right, &templates);
        spec.row_budget = Some(1);

        // Act
        let joined = execute_loaded_join(
            env,
            spec,
            &["left.key".to_owned()],
            &["right.key".to_owned()],
        )
        .expect("bounded typed join");
        let (batches, _) = finish_retained_join(env, joined).expect("typed completion");

        // Assert
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 1);
        assert_eq!(
            batches[0][0].get("right.payload"),
            Some(&Value::String("r1".to_owned()))
        );
        let joins = env.cassie.runtime.snapshot().joins;
        assert_eq!(joins.last_strategy, "typed_hash");
        assert_eq!(joins.left_input_rows_total, 3);
        assert_eq!(joins.right_input_rows_total, 3);
        assert_eq!(joins.vectorized_build_rows_total, 2);
        assert_eq!(joins.vectorized_probe_rows_total, 1);
        assert_eq!(joins.matched_rows_total, 1);
        assert_eq!(joins.output_rows_total, 1);
        assert_eq!(joins.vectorized_batches_total, 1);
        drop(batches);
        drop(input);
    });
}

#[test]
fn should_join_authoritative_fact_batches_to_a_filtered_heap_dimension() {
    // Arrange
    let (cassie, session) = authoritative_fact_join_fixture();
    let column_vector_before = cassie.midge.column_vector_reads_for_diagnostics();
    let query = |fact: &str| {
        format!(
            "SELECT f.id, d.label FROM {fact} AS f INNER JOIN \
             (SELECT join_key, label FROM join_dimension WHERE active = TRUE) AS d \
             ON f.join_key = d.join_key ORDER BY f.id, d.label"
        )
    };
    let joins_before = cassie.runtime.snapshot().joins;

    // Act
    let mut column_rows = cassie
        .execute_sql(&session, &query("join_fact_column"), vec![])
        .expect("column fact join")
        .rows()
        .to_vec();
    let column_vector_reads = cassie
        .midge
        .column_vector_reads_for_diagnostics()
        .since(column_vector_before);
    let joins_after = cassie.runtime.snapshot().joins;
    let mut heap_rows = cassie
        .execute_sql(&session, &query("join_fact_heap"), vec![])
        .expect("heap oracle join")
        .rows()
        .to_vec();
    column_rows.sort_by_key(|row| format!("{row:?}"));
    heap_rows.sort_by_key(|row| format!("{row:?}"));

    // Assert
    assert_eq!(column_rows, heap_rows);
    assert_eq!(
        column_rows,
        vec![
            vec![
                Value::Int64(
                    i64::try_from(cassie_storage::adapter::COLUMN_VECTOR_BATCH_ROWS)
                        .expect("batch size fits BIGINT")
                ),
                Value::String("first".to_owned()),
            ],
            vec![
                Value::Int64(
                    i64::try_from(cassie_storage::adapter::COLUMN_VECTOR_BATCH_ROWS)
                        .expect("batch size fits BIGINT")
                ),
                Value::String("second".to_owned()),
            ],
        ]
    );
    assert!(column_vector_reads.batches > 1);
    assert_eq!(column_vector_reads.row_documents_built, 0);
    let build_rows = joins_after
        .vectorized_build_rows_total
        .saturating_sub(joins_before.vectorized_build_rows_total);
    assert_eq!(
        joins_after.vectorized_joins,
        joins_before.vectorized_joins + 1
    );
    assert_eq!(joins_after.last_strategy, "typed_hash");
    assert_eq!(build_rows, 3, "active dimension build rows");
}

fn authoritative_fact_join_fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.vectorized_joins_enabled = true;
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    config.limits.operator_switching_enabled = crate::config::OperatorSwitchingEnabled::disabled();
    config.limits.parallel_scan_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in [
        concat!(
            "CREATE TABLE join_fact_column (id BIGINT, join_key BIGINT) ",
            "WITH (storage = column_store)"
        ),
        "CREATE TABLE join_fact_heap (id BIGINT, join_key BIGINT)",
        "CREATE TABLE join_dimension (join_key BIGINT, active BOOLEAN, label TEXT)",
        concat!(
            "INSERT INTO join_dimension VALUES ",
            "(10, TRUE, 'first'), (10, TRUE, 'second'), ",
            "(10, FALSE, 'filtered'), (20, TRUE, 'third')"
        ),
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("fixture SQL");
    }
    let fact_ids = (0..=cassie_storage::adapter::COLUMN_VECTOR_BATCH_ROWS).collect::<Vec<_>>();
    for rows in fact_ids.chunks(250) {
        let values = rows
            .iter()
            .map(|id| {
                let join_key = if *id == cassie_storage::adapter::COLUMN_VECTOR_BATCH_ROWS {
                    10
                } else {
                    99
                };
                format!("({id}, {join_key})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        for table in ["join_fact_column", "join_fact_heap"] {
            cassie
                .execute_sql(
                    &session,
                    &format!("INSERT INTO {table} VALUES {values}"),
                    vec![],
                )
                .expect("fact rows");
        }
    }
    (cassie, session)
}

#[test]
fn should_release_nested_candidates_rejected_by_the_predicate() {
    // Arrange
    with_fixture(false, |env| {
        let left = [row("left", 1, &"l".repeat(4096))];
        let right = [row("right", 1, &"r".repeat(4096))];
        let templates = templates();
        let on = Expr::BoolLiteral(false);
        let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
        let input_bytes = env.controls.current_query_memory_bytes();
        let before = env.cassie.runtime.snapshot();

        // Act
        let joined = execute_loaded_join(
            env,
            rows_spec(JoinKind::Inner, &on, &left, &right, &templates),
            &["left.key".to_owned()],
            &["right.key".to_owned()],
        )
        .expect("rejected candidates complete");

        // Assert
        assert!(joined.rows.is_empty());
        assert!(env.controls.peak_query_memory_bytes() > input_bytes + 2 * 4096);
        assert!(
            env.controls.current_query_memory_bytes() < input_bytes + 4096,
            "only the layout outlives a rejected candidate"
        );
        assert_eq!(
            env.cassie.runtime.snapshot().joins.executions,
            before.joins.executions
        );
        let (batches, _) = finish_retained_join(env, joined).expect("empty completion");
        assert!(batches.is_empty());
        assert_eq!(env.controls.current_query_memory_bytes(), input_bytes);
        drop(input);
    });
}

#[test]
fn should_keep_nested_null_extended_rows_charged_until_drop() {
    // Arrange
    let on = Expr::BoolLiteral(false);

    // Act
    let rows = outer_rows(&on);

    // Assert
    assert_null_extended_rows(&rows);
}

#[test]
fn should_keep_merge_null_extended_rows_charged_until_drop() {
    // Arrange
    let on = equality();

    // Act
    let rows = outer_rows(&on);

    // Assert
    assert_null_extended_rows(&rows);
}

#[test]
fn should_keep_hash_fanout_rows_charged_until_drop() {
    // Arrange
    let vectorized = true;

    // Act
    let rows = fanout_rows(vectorized);

    // Assert
    assert_eq!(
        rows,
        vec![
            (Value::Int64(1), Value::String("r1".to_owned())),
            (Value::Int64(1), Value::String("r2".to_owned()))
        ]
    );
}

#[test]
fn should_keep_merge_fanout_rows_charged_until_drop() {
    // Arrange
    let vectorized = false;

    // Act
    let rows = fanout_rows(vectorized);

    // Assert
    assert_eq!(
        rows,
        vec![
            (Value::Int64(1), Value::String("r1".to_owned())),
            (Value::Int64(1), Value::String("r2".to_owned()))
        ]
    );
}

#[test]
fn should_keep_lateral_output_charged_after_its_right_source_drops() {
    // Arrange
    with_fixture(false, |env| {
        let crate::sql::QueryStatement::Select(select) =
            crate::sql::parse_statement("SELECT 1 AS key")
                .expect("constant SELECT")
                .statement
        else {
            panic!("SELECT fixture")
        };
        let left_source = QuerySource::SingleRow;
        let right_source = QuerySource::Subquery {
            alias: "right".to_owned(),
            select,
            lateral: true,
        };
        let on = Expr::BoolLiteral(true);
        let left_batches = vec![vec![row("left", 1, "l1"), row("left", 2, "l2")]];
        let mut context = super::CteContext::new();

        // Act
        let (batches, _) = execute_lateral_join(
            env,
            &JoinExecutionSpec {
                source: &crate::sql::QuerySource::SingleRow,
                left: &left_source,
                right: &right_source,
                kind: JoinKind::Cross,
                on: &on,
                scope: crate::executor::execution::source::SourceRowScope::default(),
                row_budget: None,
                traversal: cassie_storage::adapter::RowTraversal::CompleteSource,
            },
            &mut context,
            left_batches,
            None,
        )
        .expect("actual lateral source execution");

        // Assert
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 2);
        assert!(env.controls.current_query_memory_bytes() > 0);
        assert_eq!(
            batches[0][0].get("left.payload"),
            Some(&Value::String("l1".to_owned()))
        );
        assert_eq!(
            batches[0][1].get("left.payload"),
            Some(&Value::String("l2".to_owned()))
        );
        drop(batches);
    });
}

fn outer_rows(on: &Expr) -> Vec<(Value, Value)> {
    let mut output = Vec::new();
    with_fixture(false, |env| {
        let left = [row("left", 1, "l")];
        let right = [row("right", 2, "r")];
        let templates = templates();
        let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
        let input_bytes = env.controls.current_query_memory_bytes();
        let before = env.cassie.runtime.snapshot();
        let joined = execute_loaded_join(
            env,
            rows_spec(JoinKind::Full, on, &left, &right, &templates),
            &["left.key".to_owned()],
            &["right.key".to_owned()],
        )
        .expect("outer kernel");
        assert_eq!(
            env.cassie.runtime.snapshot().joins.executions,
            before.joins.executions
        );
        let (batches, _) = finish_retained_join(env, joined).expect("outer completion");
        assert!(env.controls.current_query_memory_bytes() > input_bytes);
        output = batches
            .iter()
            .flatten()
            .map(|row| {
                (
                    row.get("left.key").unwrap().clone(),
                    row.get("right.key").unwrap().clone(),
                )
            })
            .collect();
        drop(batches);
        assert_eq!(env.controls.current_query_memory_bytes(), input_bytes);
        assert_eq!(
            env.cassie.runtime.snapshot().joins.executions,
            before.joins.executions + 1
        );
        drop(input);
    });
    output
}

fn fanout_rows(vectorized: bool) -> Vec<(Value, Value)> {
    let mut output = Vec::new();
    with_fixture(vectorized, |env| {
        let left = [row("left", 1, "l")];
        let right = [row("right", 1, "r1"), row("right", 1, "r2")];
        let templates = templates();
        let on = equality();
        let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
        let input_bytes = env.controls.current_query_memory_bytes();
        let joined = execute_loaded_join(
            env,
            rows_spec(JoinKind::Inner, &on, &left, &right, &templates),
            &["left.key".to_owned()],
            &["right.key".to_owned()],
        )
        .expect("fanout kernel");
        let (batches, _) = finish_retained_join(env, joined).expect("fanout completion");
        assert!(env.controls.current_query_memory_bytes() > input_bytes);
        output = batches
            .iter()
            .flatten()
            .map(|row| {
                (
                    row.get("left.key").unwrap().clone(),
                    row.get("right.payload").unwrap().clone(),
                )
            })
            .collect();
        drop(batches);
        assert_eq!(env.controls.current_query_memory_bytes(), input_bytes);
        drop(input);
    });
    output
}

fn rows_spec<'a>(
    kind: JoinKind,
    on: &'a Expr,
    left: &'a [BatchRow],
    right: &'a [BatchRow],
    templates: &'a (BatchRow, BatchRow),
) -> JoinRowsSpec<'a> {
    JoinRowsSpec {
        predicate_context: None,
        sources: None,
        kind,
        on,
        left_rows: left,
        right_rows: right,
        left_template: &templates.0,
        right_template: &templates.1,
        row_budget: None,
    }
}

fn row(side: &str, key: i64, payload: &str) -> BatchRow {
    BatchRow::new(vec![
        (format!("{side}.key").into(), Value::Int64(key)),
        (
            format!("{side}.payload").into(),
            Value::String(payload.to_owned()),
        ),
    ])
}

fn templates() -> (BatchRow, BatchRow) {
    let row = |side| {
        BatchRow::new(vec![
            (format!("{side}.key").into(), Value::Null),
            (format!("{side}.payload").into(), Value::Null),
        ])
    };
    (row("left"), row("right"))
}

fn equality() -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column("left.key".to_owned())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Column("right.key".to_owned())),
    }
}

fn assert_null_extended_rows(rows: &[(Value, Value)]) {
    assert_eq!(
        rows,
        &[
            (Value::Int64(1), Value::Null),
            (Value::Null, Value::Int64(2))
        ]
    );
}

fn with_fixture(vectorized: bool, run: impl FnOnce(&SourceExecutionEnv<'_>)) {
    let path = std::env::temp_dir().join(format!("cassie-join-output-{}", uuid::Uuid::new_v4()));
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_timeout_ms = 0;
    config.limits.query_memory_budget_bytes = 64 * 1024;
    config.limits.vectorized_joins_enabled = vectorized;
    let cassie =
        Cassie::new_with_data_dir_and_config(&path, config.clone()).expect("controlled Cassie");
    let controls = QueryExecutionControls::from_limits(&config.limits, Instant::now());
    let functions = HashMap::new();
    run(&SourceExecutionEnv {
        cassie: &cassie,
        session: None,
        binding_context: None,
        user_functions: &functions,
        params: &[],
        parameter_type_oids: &[],
        controls: &controls,
        columns: None,
    });
    assert_eq!(controls.current_query_memory_bytes(), 0);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_charge_loaded_inputs_once_through_the_move_to_one_list() {
    // Arrange
    with_fixture(false, |env| {
        let mut batches = vec![
            vec![row("left", 1, "payload")],
            vec![row("left", 2, "other")],
        ];
        batch::settle(env.controls, &mut batches, None).expect("input lease");
        let held = env.controls.current_query_memory_bytes();

        // Act
        let (rows, memory) = super::prepare_join_rows(env, batches, ExplainPhase::JoinPrepareLeft)
            .expect("the input and its new list fit");

        // Assert
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.capacity(), 2);
        assert_eq!(
            rows[0].get("left.payload"),
            Some(&Value::String("payload".to_owned()))
        );
        assert_eq!(env.controls.current_query_memory_bytes(), held);
        assert_eq!(
            env.controls.peak_query_memory_bytes(),
            held + 2 * std::mem::size_of::<BatchRow>()
        );
        assert_eq!(memory.bytes(), 0);
        drop(rows);
        drop(memory);
        assert_eq!(env.controls.current_query_memory_bytes(), 0);
    });
}

#[test]
fn should_admit_existing_alias_capacity_before_moving_join_inputs() {
    // Arrange
    with_fixture(false, |env| {
        let mut aliases = Vec::with_capacity(64);
        aliases.push(("left.value".into(), 0));
        let alias_backing = aliases.capacity() * std::mem::size_of::<(ColumnName, usize)>();
        let row = BatchRow::with_aliases(vec![("value".into(), Value::Int64(1))], aliases);
        assert!(row.query_memory().is_none());
        assert_eq!(row.aliases().len(), 1);
        let batches = vec![vec![row]];

        // Act
        let (rows, memory) = super::prepare_join_rows(env, batches, ExplainPhase::JoinPrepareLeft)
            .expect("valid input with retained spare aliases fits");

        // Assert
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.capacity(), 1);
        assert_eq!(rows[0].get("left.value"), Some(&Value::Int64(1)));
        assert!(
            env.controls.current_query_memory_bytes() >= alias_backing,
            "moved alias backing alone retains {alias_backing} bytes but only {} are admitted",
            env.controls.current_query_memory_bytes(),
        );
        drop(rows);
        drop(memory);
        assert_eq!(env.controls.current_query_memory_bytes(), 0);
    });
}

#[test]
fn should_release_retained_join_output_after_a_boolean_predicate_error() {
    // Arrange
    with_fixture(false, |env| {
        let left = [row("left", 1, &"l".repeat(1024))];
        let right_row = |accepted| {
            BatchRow::new(vec![
                ("right.key".into(), Value::Int64(1)),
                ("right.payload".into(), Value::String("r".repeat(1024))),
                ("right.accepted".into(), accepted),
            ])
        };
        let right = [
            right_row(Value::Bool(true)),
            right_row(Value::String("no".to_owned())),
        ];
        let templates = templates();
        let on = Expr::Column("right.accepted".to_owned());
        let input = reserve_join_rows(env, &left, &right).expect("complete inputs fit");
        let input_bytes = env.controls.current_query_memory_bytes();
        let mut combiner = crate::executor::batch::RowCombiner::new();
        let layout = combiner
            .layout_bytes(&[&left[0], &right[0]])
            .expect("layout of both candidates");
        let first_output = combiner
            .row_bytes(&[&left[0], &right[0]])
            .expect("first retained candidate");
        let second_output = combiner
            .row_bytes(&[&left[0], &right[1]])
            .expect("second retained candidate");
        let slot = std::mem::size_of::<BatchRow>();
        let expected = [
            input_bytes + right.len() + layout + first_output,
            input_bytes + right.len() + layout + first_output + second_output + 4 * slot,
        ];
        assert!(expected[1] < env.controls.query_memory_budget_bytes);
        let calls = std::cell::Cell::new(0);
        let observed = std::cell::Cell::new([0; 2]);
        let probe = |phase| {
            assert_eq!(phase, super::JoinRetentionPhase::NestedOutput);
            let index = calls.get();
            assert!(index < 2);
            let mut charges = observed.get();
            charges[index] = env.controls.current_query_memory_bytes();
            observed.set(charges);
            calls.set(index + 1);
            Ok(())
        };
        let retention = super::JoinRetentionContext::with_probe(&probe);
        let before = env.cassie.runtime.snapshot();

        // Act
        let result = super::execute_loaded_join_with_context(
            env,
            rows_spec(JoinKind::Inner, &on, &left, &right, &templates),
            &["left.key".to_owned()],
            &["right.key".to_owned(), "right.accepted".to_owned()],
            || {},
            &retention,
        );

        // Assert
        assert!(matches!(
            result,
            Err(super::QueryError::General(ref message))
                if message == "Boolean expression requires BOOLEAN or SQL NULL"
        ));
        assert_eq!(calls.get(), 2);
        assert_eq!(observed.get(), expected);
        assert_eq!(env.controls.current_query_memory_bytes(), input_bytes);
        assert_eq!(env.controls.peak_query_memory_bytes(), expected[1]);
        let after = env.cassie.runtime.snapshot();
        assert_eq!(after.joins.executions, before.joins.executions);
        assert_eq!(after.joins.scalar_joins, before.joins.scalar_joins);
        assert_eq!(
            after.joins.matched_rows_total,
            before.joins.matched_rows_total
        );
        assert_eq!(
            after.joins.output_rows_total,
            before.joins.output_rows_total
        );
        assert_eq!(after.joins.last_strategy, before.joins.last_strategy);
        assert_eq!(
            after.adaptive_candidates.operator_switch_successes,
            before.adaptive_candidates.operator_switch_successes
        );
        drop(input);
        assert_eq!(env.controls.current_query_memory_bytes(), 0);
    });
}

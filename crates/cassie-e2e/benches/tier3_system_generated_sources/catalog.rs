//! Resolve catalog identities and inspect SQL-visible relation metadata.
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_bench_support::stress::CassieStressRunner;
use cassie_runtime::controls::QueryCancellationHandle;

use super::request_memory::{check_retired, open, should_materialize_expected_rows, Observation};

const BUDGET: usize = 16 * 1024 * 1024;
const RESULT_ROWS: i64 = 16;
const SCHEMAS: &[&str] = &["CREATE SCHEMA first_schema", "CREATE SCHEMA second_schema"];
const RELATIONS: &[&str] = &[
    "CREATE TABLE first_schema.item (id INT PRIMARY KEY)",
    "CREATE TABLE second_schema.item (id INT PRIMARY KEY)",
];
const ROUTINES: &[&str] = &[
    r#"CREATE FUNCTION first_schema.twin(x INT) RETURNS INT AS "x + 10""#,
    r#"CREATE FUNCTION second_schema.twin(x INT) RETURNS INT AS "x + 20""#,
];
const RELATION_COUNT: &str = "SELECT count(*) FROM pg_catalog.pg_class WHERE relname = 'item'";

fn seed(cassie: &Cassie, session: &CassieSession, objects: &[&str]) {
    for statement in SCHEMAS.iter().chain(objects) {
        execute_setup(cassie, session, statement);
    }
    execute_setup(
        cassie,
        session,
        "SET search_path TO first_schema, second_schema",
    );
}

fn execute_setup(cassie: &Cassie, session: &CassieSession, statement: &str) {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("catalog fixture statement {statement:?}: {error}"));
}

fn should_retain_catalog_rows_until_rollback(cassie: &Cassie, reader: &CassieSession) {
    // Arrange
    let writer = cassie.create_session("root", None);
    execute_setup(cassie, &writer, "CREATE SCHEMA third_schema");
    execute_setup(
        cassie,
        reader,
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
    );
    let count = || {
        let result = cassie
            .execute_sql(reader, RELATION_COUNT, vec![])
            .expect("read relation count");
        let [row] = result.rows() else {
            panic!("one relation count row expected");
        };
        let [Value::Int64(count)] = row.as_slice() else {
            panic!("one bigint relation count expected");
        };
        *count
    };
    let initial = count();

    // Act
    execute_setup(
        cassie,
        &writer,
        "CREATE TABLE third_schema.item (id INT PRIMARY KEY)",
    );
    let retained = count();
    execute_setup(cassie, reader, "ROLLBACK");
    let current = count();

    // Assert
    assert_eq!([initial, retained, current], [2, 2, 3]);
    assert_eq!(reader.transaction_status(), "idle");
}

fn measure(
    runner: &mut CassieStressRunner,
    workload: &str,
    projection: &str,
    objects: &[&str],
    expected_columns: &[Value],
    snapshot_preflight: Option<fn(&Cassie, &CassieSession)>,
) {
    let case = super::generated_case(workload);
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let sql = format!(
        "SELECT s.value, {projection} FROM generate_series(1,{}) s(value) LIMIT {RESULT_ROWS}",
        super::ROWS
    );
    let expected = (1..=RESULT_ROWS)
        .map(|value| {
            let mut row = vec![Value::Int64(value)];
            row.extend_from_slice(expected_columns);
            row
        })
        .collect::<Vec<_>>();

    let preflight = open(BUDGET, BUDGET);
    let reader = preflight.create_session("root", None);
    seed(&preflight, &reader, objects);
    let path = should_materialize_expected_rows(&preflight, &reader, &sql, &expected, BUDGET);
    if let Some(check_snapshot) = snapshot_preflight {
        check_snapshot(&preflight, &reader);
        check_retired(&preflight, BUDGET);
    }
    drop(reader);
    preflight.shutdown();

    let cassie = open(BUDGET, BUDGET);
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, objects);
    let metrics = cassie.clone();
    runner.measure_batch(
        case.parameter("catalog_objects", objects.len().to_string())
            .parameter("query_budget_bytes", BUDGET.to_string())
            .parameter("shared_budget_bytes", BUDGET.to_string())
            .metadata("setup_time_ns", started.elapsed().as_nanos().to_string())
            .preflight_evidence(path.selected_access_path(), path.fallback_reason())
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            cassie
                .execute_sql_with_cancellation_converted(
                    &session,
                    &sql,
                    vec![],
                    &QueryCancellationHandle::new(),
                    |result, controls| {
                        assert_eq!(result.rows(), expected);
                        let peak = controls.peak_query_memory_bytes();
                        assert!((1..=BUDGET).contains(&peak));
                        Ok(Observation {
                            rows: u64::try_from(result.row_count()).expect("result length"),
                            peak_bytes: u64::try_from(peak).expect("peak bytes"),
                        })
                    },
                )
                .expect("read generated catalog projection")
        },
    );
    check_retired(&cassie, BUDGET);
    cassie.shutdown();
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    measure(
        runner,
        "catalog_relation_lookup",
        "to_regclass('item')::text, 'second_schema.item'::regclass::text, \
         to_regclass('missing_item')::text",
        RELATIONS,
        &[
            Value::String("item".into()),
            Value::String("second_schema.item".into()),
            Value::Null,
        ],
        None,
    );
    measure(
        runner,
        "catalog_routine_lookup",
        "to_regprocedure('twin(integer)')::text, 'second_schema.twin(integer)'::regprocedure::text, \
         to_regprocedure('twin(text)')::text",
        ROUTINES,
        &[
            Value::String("twin(integer)".into()),
            Value::String("second_schema.twin(integer)".into()),
            Value::Null,
        ],
        None,
    );
    measure(
        runner,
        "catalog_relation_introspection",
        &format!("({RELATION_COUNT}) AS relation_count"),
        RELATIONS,
        &[Value::Int64(2)],
        Some(should_retain_catalog_rows_until_rollback),
    );
}

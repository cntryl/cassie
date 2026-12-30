//! Embedded coverage of the constraint lifecycle on a populated table.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use cassie::app::{Cassie, CassieSession};
use cassie::catalog::{FieldConstraint, IndexMeta, NotNullOwnership};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    BenchmarkObservation, CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_runtime::controls::QueryCancellationHandle;
use serde_json::{json, Map};

use super::workloads::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};

const TABLE: &str = "ddl_wide";
const FIELD_COUNT: usize = 32;
const QUERY_BUDGET_BYTES: usize = 128 * 1024 * 1024;
const STORAGE_MEMORY_BUDGET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const STORAGE_MEMTABLE_SIZE_BYTES: usize = 512 * 1024 * 1024;
const DROP_MISSING: &str = "ALTER TABLE ddl_wide DROP CONSTRAINT IF EXISTS absent_target";
const DROP_MISSING_SAME_SUFFIX: &str =
    "ALTER TABLE ddl_wide DROP CONSTRAINT IF EXISTS absent_unique";
const ADD_PRIMARY_KEY: &str = "ALTER TABLE ddl_wide ADD PRIMARY KEY (item_id, tenant_id)";
const DROP_PRIMARY_KEY: &str = "ALTER TABLE ddl_wide DROP CONSTRAINT ddl_wide_pkey";
const COUNT_ROWS: &str = "SELECT COUNT(*) FROM ddl_wide";
const NO_INDEXES: [IndexMeta; 0] = [];

pub(super) fn run(runner: &mut CassieStressRunner) {
    let cases = [
        (
            case("ddl_drop_missing_constraint", "100k-ddl"),
            DROP_MISSING,
        ),
        (
            case(
                "ddl_drop_missing_constraint_same_suffix",
                "100k-ddl-same-suffix",
            ),
            DROP_MISSING_SAME_SUFFIX,
        ),
    ];
    if !cases.iter().any(|(case, _)| runner.is_enabled(case)) {
        return;
    }

    let started = Instant::now();
    should_keep_wide_constraints_and_round_trip_generated_primary_key();
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, super::FIXTURE_ROWS);
    assert_row_count(&cassie, &session, super::FIXTURE_ROWS);
    assert_boundary_rows(&cassie, super::FIXTURE_ROWS);
    let expected = cassie.catalog.get_constraints(TABLE);
    assert_eq!(expected.len(), FIELD_COUNT + 1);
    assert!(expected.iter().all(|constraint| constraint.not_null));
    assert_eq!(cassie.catalog.list_indexes(TABLE), NO_INDEXES);

    let setup_time = started.elapsed();
    for (case, sql) in cases {
        if runner.is_enabled(&case) {
            measure(runner, case, &cassie, &session, sql, setup_time);
            assert_eq!(cassie.catalog.get_constraints(TABLE), expected);
            assert_eq!(cassie.catalog.list_indexes(TABLE), NO_INDEXES);
        }
    }

    assert_row_count(&cassie, &session, super::FIXTURE_ROWS);
    assert_boundary_rows(&cassie, super::FIXTURE_ROWS);
    let snapshot = cassie.runtime().snapshot();
    assert_eq!(snapshot.execution_result_cache.hits, 0);
    assert_eq!(snapshot.query.current_accounted_memory_bytes, 0);
    assert_eq!(snapshot.runtime.running_queries, 0);
    assert_eq!(session.transaction_status(), "idle");
    drop(session);
    cassie.shutdown();
}

fn case(workload: &str, scale: &str) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Representative,
            super::FIXTURE_ROWS,
            "tier3_system_query/100k-ddl",
        ),
        OperationUnit::Statement,
    )
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    setup_time: Duration,
) {
    let metrics = Cassie::clone(cassie);
    let storage = cassie.midge.native_memory_configuration();
    runner.measure_batch(
        case.parameter("fixture_storage_mode", storage.mode)
            .parameter("storage_memory_budget_bytes", storage.total.to_string())
            .parameter(
                "storage_memtable_size_bytes",
                storage.memtable_limit.to_string(),
            )
            .parameter("field_count", (FIELD_COUNT + 2).to_string())
            .parameter("constraint_count", (FIELD_COUNT + 1).to_string())
            .parameter(
                "fixture_write_batch_rows",
                BENCH_DOCUMENT_WRITE_BATCH_ROWS.to_string(),
            )
            .parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string())
            .metadata("command_tag", "ALTER TABLE")
            .metadata("setup_time_ns", setup_time.as_nanos().to_string())
            .runtime_evidence(move || metrics.metrics()),
        1,
        || {
            cassie
                .execute_sql_with_cancellation_converted(
                    session,
                    sql,
                    vec![],
                    &QueryCancellationHandle::new(),
                    |result, controls| {
                        assert_eq!(result.command(), "ALTER TABLE");
                        assert_eq!(result.row_count(), 0);
                        let peak = controls.peak_query_memory_bytes();
                        assert!(peak <= QUERY_BUDGET_BYTES);
                        Ok(DdlObservation(
                            u64::try_from(peak).expect("request peak fits u64"),
                        ))
                    },
                )
                .expect("drop absent constraint with IF EXISTS")
        },
    );
}

struct DdlObservation(u64);

impl BenchmarkObservation for DdlObservation {
    fn cardinality(&self) -> u64 {
        0
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        Some(self.0)
    }
}

fn open() -> Cassie {
    let mut config = CassieRuntimeConfig::from_env().expect("DDL benchmark runtime config");
    // Memory mode retains the populated fixture in memtables and does not flush it.
    config.storage_memory_budget_bytes = Some(STORAGE_MEMORY_BUDGET_BYTES);
    config.storage_memtable_size_bytes = Some(STORAGE_MEMTABLE_SIZE_BYTES);
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    let cassie = Cassie::new_in_memory_with_config(config).expect("open DDL memory fixture");
    let storage = cassie.midge.native_memory_configuration();
    assert_eq!(storage.mode, "memory");
    assert_eq!(storage.total, STORAGE_MEMORY_BUDGET_BYTES);
    assert_eq!(storage.memtable_limit, STORAGE_MEMTABLE_SIZE_BYTES);
    cassie.startup().expect("start DDL memory fixture");
    cassie
}

fn seed(cassie: &Cassie, session: &CassieSession, rows: usize) {
    let mut create = String::from("CREATE TABLE ddl_wide (item_id BIGINT, tenant_id INT NOT NULL");
    let mut rule_values = Map::new();
    for index in 0..FIELD_COUNT {
        let field = format!("rule_{index:02}");
        write!(create, ", {field} SMALLINT NOT NULL DEFAULT 7")
            .expect("write closed fixture declaration");
        rule_values.insert(field, json!(7));
    }
    create.push(')');
    cassie
        .execute_sql(session, &create, vec![])
        .expect("create wide DDL fixture");

    // The table is fresh and index-free. Provide the declared default values in each stored row.
    for range in bench_document_write_batch_ranges(rows) {
        let expected = range.len();
        let documents = range
            .map(|item| {
                let mut values = rule_values.clone();
                values.insert("item_id".to_owned(), json!(item));
                values.insert("tenant_id".to_owned(), json!(item % 64));
                (Some(item.to_string()), serde_json::Value::Object(values))
            })
            .collect();
        let ids = cassie
            .midge
            .put_fresh_documents(TABLE, documents)
            .expect("load fresh DDL fixture rows");
        assert_eq!(ids.len(), expected);
    }
}

fn assert_boundary_rows(cassie: &Cassie, rows: usize) {
    for item in [0, rows - 1] {
        let row = cassie
            .midge
            .get_document(TABLE, &item.to_string())
            .expect("read DDL fixture boundary")
            .expect("find DDL fixture boundary");
        let fields = row.payload.as_object().expect("DDL fixture row fields");
        assert_eq!(fields.len(), FIELD_COUNT + 2);
        assert_eq!(fields["item_id"], json!(item));
        assert_eq!(fields["tenant_id"], json!(item % 64));
        for index in 0..FIELD_COUNT {
            assert_eq!(fields[format!("rule_{index:02}").as_str()], json!(7));
        }
    }
}

fn assert_row_count(cassie: &Cassie, session: &CassieSession, rows: usize) {
    let result = cassie
        .execute_sql(session, COUNT_ROWS, vec![])
        .expect("count loaded DDL rows");
    let expected = Value::Int64(i64::try_from(rows).expect("fixture count fits bigint"));
    assert_eq!(result.rows(), &[vec![expected]]);
}

fn should_keep_wide_constraints_and_round_trip_generated_primary_key() {
    // Arrange
    let cassie = open();
    let session = cassie.create_session("root", None);
    seed(&cassie, &session, 2);
    let constraints = cassie.catalog.get_constraints(TABLE);
    assert_eq!(constraints.len(), FIELD_COUNT + 1);
    assert!(constraints.iter().all(|constraint| constraint.not_null));
    assert_eq!(cassie.catalog.list_indexes(TABLE), NO_INDEXES);

    // Act
    let missing = cassie
        .execute_sql(&session, DROP_MISSING, vec![])
        .expect("ignore an absent DDL constraint");
    let after_missing = cassie.catalog.get_constraints(TABLE);
    let missing_same_suffix = cassie
        .execute_sql(&session, DROP_MISSING_SAME_SUFFIX, vec![])
        .expect("ignore an absent DDL constraint with a generated-name suffix");
    let after_missing_same_suffix = cassie.catalog.get_constraints(TABLE);
    let added = cassie
        .execute_sql(&session, ADD_PRIMARY_KEY, vec![])
        .expect("add generated composite primary key");
    let active = cassie.catalog.get_constraints(TABLE);
    let indexes = cassie.catalog.list_indexes(TABLE);
    let dropped = cassie
        .execute_sql(&session, DROP_PRIMARY_KEY, vec![])
        .expect("drop generated composite primary key");
    let null_error = cassie
        .execute_sql(
            &session,
            "INSERT INTO ddl_wide (item_id, tenant_id) VALUES (NULL, 1)",
            vec![],
        )
        .expect_err("NOT NULL remains after dropping the primary key");

    // Assert
    for result in [missing, missing_same_suffix, added, dropped] {
        assert_eq!(result.command(), "ALTER TABLE");
        assert_eq!(result.row_count(), 0);
    }
    assert_eq!(after_missing, constraints);
    assert_eq!(after_missing_same_suffix, constraints);
    let key_members = active
        .iter()
        .filter(|constraint| constraint.primary_key)
        .collect::<Vec<_>>();
    assert_eq!(key_members.len(), 2);
    assert!(key_members
        .iter()
        .all(|constraint| constraint.primary_key_name.as_deref() == Some("ddl_wide_pkey")));
    let [index] = indexes.as_slice() else {
        panic!("one composite primary-key index expected");
    };
    assert_eq!(index.name, "ddl_wide_pkey");
    assert_eq!(index.normalized_fields(), ["item_id", "tenant_id"]);
    assert_eq!(cassie.catalog.list_indexes(TABLE), NO_INDEXES);
    let remaining = cassie.catalog.get_constraints(TABLE);
    let (item_not_null, unchanged): (Vec<_>, Vec<_>) = remaining
        .into_iter()
        .partition(|constraint| constraint.field == "item_id");
    let [item_not_null] = item_not_null.as_slice() else {
        panic!("one remaining NOT NULL constraint on item_id expected");
    };
    let oid = key_members
        .iter()
        .find(|member| member.field == "item_id")
        .and_then(|member| member.not_null_oid)
        .expect("NOT NULL OID assigned with the primary key");
    assert!(oid > 0);
    let mut expected = FieldConstraint::new("item_id");
    expected.not_null = true;
    expected.not_null_ownership = NotNullOwnership::Explicit;
    expected.not_null_name = Some("ddl_wide_item_id_not_null".into());
    expected.not_null_oid = Some(oid);
    assert_eq!(*item_not_null, expected);
    assert_eq!(unchanged, constraints);
    assert_eq!(null_error.sql_state(), "23502");
    assert_row_count(&cassie, &session, 2);
    assert_boundary_rows(&cassie, 2);
    assert_eq!(session.transaction_status(), "idle");
    drop(session);
    cassie.shutdown();
}

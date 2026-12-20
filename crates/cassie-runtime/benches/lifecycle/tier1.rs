//! One runtime operation per iteration, with a separate preflight input.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::hint::black_box;
use std::sync::{atomic::AtomicU64, Arc};
use std::time::{Duration, Instant};

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_core::types::{
    enum_type::{EnumMember, EnumType},
    extended::{numeric, temporal::TemporalSession},
    DataType, EnumRef, SqlArray, TypedValue, Value, Vector,
};
use cassie_runtime::{
    cache::{hash_params, parameter_shape, ExecutionMode, ParameterShape, PlanCacheKey},
    controls::{
        ExecutionSettings, QueryCancellationHandle, QueryExecutionControls, StatementReadOwner,
        StatementWork,
    },
    engine_support::WorkerLease,
    memory::retained,
    native_result_text_bound,
    request::DEADLINE_CHECK_LANES,
    CassieError, ColumnMeta, DiagnosticError, EnumColumn, QueryResult, StorageRetryKind,
};

fn should_match_kernel_oracle<T, R>(
    fixture: &impl Fn() -> T,
    kernel: &impl Fn(&T) -> R,
    check: impl FnOnce(&T, R),
) {
    // Arrange
    let input = fixture();
    // Act
    let actual = kernel(&input);
    // Assert
    check(&input, actual);
}

fn should_distinguish_parameter_payloads(params: &[Value], actual: u64) {
    // Arrange
    let mut changed = params.to_vec();
    let identical = hash_params(&changed);
    match &mut changed[0] {
        Value::Int64(value) => *value += 1,
        Value::String(value) => value.push('!'),
        Value::Vector(value) => value.values[0] = 1.0,
        Value::Array(value) => {
            *value = SqlArray::from_elements(vec![Value::Int64(2), Value::Null]).expect("array");
        }
        Value::Json(value) => value["id"] = 2.into(),
        Value::Typed(value) => *value = TypedValue::Real(-0.0),
        _ => unreachable!("one of the six parameter cases"),
    }
    // Act
    let different = hash_params(&changed);
    // Assert
    assert_eq!(actual, identical);
    assert_ne!(actual, different);
    assert_eq!(parameter_shape(params), parameter_shape(&changed));
}

#[path = "cache_fixture.rs"]
mod cache_fixture;

use cache_fixture::{key, payload, settings};
use cassie_runtime::cache::{ExecutionResultCache, ExecutionResultCacheKey};

fn should_find_only_resident_keys(case: &Lookup, expected: bool) {
    // Arrange
    let mut hits = 0;
    // Act
    for key in &case.keys {
        if let Some(result) = case.cache.lookup(key) {
            hits += 1;
            assert_eq!(result.rows(), &[vec![Value::Int64(42)]]);
        }
    }
    // Assert
    assert_eq!(hits, if expected { case.keys.len() } else { 0 });
}

fn kernel<T, R>(
    runner: &mut CassieStressRunner,
    name: &str,
    count: u64,
    fixture: impl Fn() -> T,
    operation: impl Fn(&T) -> R,
    check: impl FnOnce(&T, R),
) {
    let case = micro(name);
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    should_match_kernel_oracle(&fixture, &operation, check);
    let input = fixture();
    runner.measure_micro_batch(
        case.metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        ),
        count,
        || {
            for _ in 0..count {
                let _ = black_box(operation(black_box(&input)));
            }
            count
        },
    );
}

fn micro(name: &str) -> StressCase {
    StressCase::new(name, "micro")
        .metadata("validated_micro", "true")
        .runtime_contract(
            FixtureDeclaration::new(FixtureClass::Kernel, 0, "tier1_hotpath_runtime/error_class"),
            OperationUnit::Operation,
        )
}

fn diagnostics(runner: &mut CassieStressRunner) {
    for (name, state, status) in [
        ("runtime_descriptor_cancel", "57014", 499),
        ("runtime_descriptor_execution", "22003", 400),
        ("runtime_descriptor_long", "22000", 400),
        ("runtime_descriptor_conflict", "23505", 409),
    ] {
        kernel(
            runner,
            name,
            1024,
            || match name {
                "runtime_descriptor_cancel" => CassieError::QueryCanceled,
                "runtime_descriptor_execution" => {
                    CassieError::Execution("bigint out of range".into())
                }
                "runtime_descriptor_conflict" => CassieError::from(DiagnosticError::new(
                    "23505",
                    "duplicate key value violates unique constraint \"users_pkey\"",
                )),
                _ => CassieError::Execution("invalid argument ".repeat(256)),
            },
            CassieError::descriptor,
            |error, actual| {
                assert_eq!((actual.sql_state, actual.http_status), (state, status));
                if let CassieError::Execution(message) = error {
                    assert_eq!(&actual.message, message);
                }
                if status == 409 {
                    assert_eq!(actual.constraint.as_deref(), Some("users_pkey"));
                }
            },
        );
    }
    kernel(
        runner,
        "runtime_diagnostic_detail",
        2048,
        || "invalid argument",
        |input| {
            DiagnosticError::new("22023", *input)
                .with_detail("expected a positive number")
                .with_hint("use 1")
                .with_position(7)
        },
        |_, actual| {
            assert_eq!(actual.message, "invalid argument");
            assert_eq!(actual.detail.as_deref(), Some("expected a positive number"));
            assert_eq!(actual.hint.as_deref(), Some("use 1"));
            assert_eq!(actual.position, Some(7));
        },
    );
    kernel(
        runner,
        "runtime_retryable_storage",
        16_384,
        || CassieError::storage_retryable(StorageRetryKind::WriteConflict, "write: ", "retry"),
        CassieError::storage_retry_kind,
        |_, actual| assert_eq!(actual, Some(StorageRetryKind::WriteConflict)),
    );
}

fn columns(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "runtime_column_text",
        2048,
        || DataType::Text,
        |ty| ColumnMeta::from_data_type("title", ty),
        |_, actual| {
            assert_eq!((actual.type_oid, actual.typlen), (25, -1));
            assert_eq!(actual.name, "title");
            assert!(!actual.user_codec());
        },
    );
    kernel(
        runner,
        "runtime_column_enum_array",
        1024,
        || {
            let descriptor = EnumRef::new(EnumType {
                oid: 20_001,
                array_oid: 20_002,
                qualified_name: "db.public.state".into(),
                name: "state".into(),
                revision: 1,
                members: vec![EnumMember {
                    member_id: 1,
                    label: "CA".into(),
                    sort_order: 1.0,
                    uncommitted: false,
                }],
            });
            DataType::Array(Box::new(DataType::Enum(descriptor)))
        },
        |ty| ColumnMeta::from_data_type("states", ty),
        |_, actual| {
            assert_eq!((actual.type_oid, actual.typlen), (20_002, -1));
            assert_eq!(
                actual.enum_column(),
                Some(EnumColumn {
                    element_oid: 20_001,
                    is_array: true
                })
            );
            assert!(actual.user_codec());
        },
    );
    for (name, expected) in [
        ("runtime_native_numeric_bound", 32),
        ("runtime_native_timestamp_bound", 259),
        ("runtime_native_real_bound", 128),
    ] {
        kernel(
            runner,
            name,
            8192,
            || {
                let input = match name {
                    "runtime_native_numeric_bound" => {
                        TypedValue::Numeric(numeric::parse_text("123.45").expect("decimal"))
                    }
                    "runtime_native_timestamp_bound" => TypedValue::TimestampTz(0),
                    _ => TypedValue::Real(f32::NAN),
                };
                (input, TemporalSession::default())
            },
            |(value, session)| native_result_text_bound(value, session).expect("valid bound"),
            |_, actual| assert_eq!(actual, expected),
        );
    }
    kernel(
        runner,
        "runtime_clone_result",
        8192,
        || payload(&controls()),
        QueryResult::clone,
        |source, actual| {
            assert!(source.shares_storage(&actual));
            assert_eq!(actual.rows(), &[vec![Value::Int64(42)]]);
        },
    );
}

fn key_hash(input: &PlanCacheKey) -> u64 {
    let mut hasher = DefaultHasher::new();
    input.hash(&mut hasher);
    hasher.finish()
}

fn identities(runner: &mut CassieStressRunner) {
    for name in [
        "runtime_hash_scalars",
        "runtime_hash_text",
        "runtime_hash_vector",
        "runtime_hash_array",
        "runtime_hash_json",
        "runtime_hash_typed",
    ] {
        kernel(
            runner,
            name,
            512,
            || match name {
                "runtime_hash_scalars" => vec![
                    Value::Int64(42),
                    Value::Null,
                    Value::Bool(true),
                    Value::Float64(-0.0),
                ],
                "runtime_hash_text" => vec![Value::String("é".repeat(2048))],
                "runtime_hash_vector" => vec![Value::Vector(Vector::new(vec![0.0; 384]))],
                "runtime_hash_array" => vec![Value::Array(
                    SqlArray::from_elements(vec![Value::Int64(1), Value::Null]).expect("array"),
                )],
                "runtime_hash_json" => vec![Value::Json(
                    serde_json::json!({"id":1,"items":[true,null,{"n":"é"}]}),
                )],
                _ => vec![
                    Value::Typed(TypedValue::Real(0.0)),
                    Value::Typed(TypedValue::Numeric(
                        numeric::parse_text("2.50").expect("numeric"),
                    )),
                ],
            },
            |params| hash_params(params),
            |params, hash| should_distinguish_parameter_payloads(params, hash),
        );
    }
    kernel(
        runner,
        "runtime_parameter_shape",
        4096,
        || {
            vec![
                Value::Null,
                Value::Bool(false),
                Value::Int64(42),
                Value::Float64(0.5),
                Value::Typed(TypedValue::Date(1)),
                Value::Vector(Vector::new(vec![1.0; 64])),
                Value::Json(serde_json::json!({})),
                Value::Array(SqlArray::empty()),
            ]
        },
        |params| parameter_shape(params),
        |_, actual| {
            use ParameterShape as P;
            assert_eq!(
                actual,
                [
                    P::Null,
                    P::Bool,
                    P::Int64,
                    P::Float64,
                    P::String,
                    P::Vector(64),
                    P::Json,
                    P::Array
                ]
            );
        },
    );
    kernel(
        runner,
        "runtime_plan_key_hash",
        2048,
        || PlanCacheKey {
            sql_fingerprint: 42,
            schema_epoch: 1,
            data_epoch: 2,
            index_feedback_epoch: 3,
            cost_model_version: 1,
            adaptive_config_hash: 0,
            parameter_shape: vec![ParameterShape::Int64, ParameterShape::Vector(128)],
            mode: ExecutionMode::ExtendedQuery,
            database: Some("app".into()),
            search_path: vec!["app".into(), "public".into()],
            dml_target: None,
            dml_target_identity: 0,
            dml_target_revision: 0,
            dml_catalog_epoch: 0,
            dml_parameter_oids: Vec::new(),
        },
        key_hash,
        |input, actual| {
            let mut changed = input.clone();
            assert_eq!(key_hash(&changed), actual);
            changed.schema_epoch += 1;
            assert_ne!(key_hash(&changed), actual);
        },
    );
}

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 0,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

fn accounting(runner: &mut CassieStressRunner) {
    for (name, value, expansion) in [
        ("runtime_numeric_input_radix", "0x1e3", 0),
        ("runtime_numeric_input_exponent", "-12.34e-4_096", 4096),
    ] {
        kernel(
            runner,
            name,
            4096,
            || value,
            |input| retained::numeric_input_bytes(input).expect("bound"),
            |_, actual| assert_eq!(actual, value.len() * 4 + 16 + expansion),
        );
    }
    kernel(
        runner,
        "runtime_query_reserve",
        4096,
        controls,
        |ctl| ctl.reserve_query_memory(128).expect("lease"),
        |ctl, lease| {
            assert!(lease.belongs_to(ctl));
            assert_eq!(lease.bytes(), 128);
            drop(lease);
            assert_eq!(ctl.current_query_memory_bytes(), 0);
        },
    );
    kernel(
        runner,
        "runtime_query_refusal",
        1024,
        || {
            QueryExecutionControls::from_limits(
                ExecutionSettings {
                    query_memory_budget_bytes: 127,
                    query_timeout_ms: 0,
                    ..ExecutionSettings::default()
                },
                Instant::now(),
            )
        },
        |ctl| ctl.reserve_query_memory(128).expect_err("over budget"),
        |ctl, error| {
            assert!(
                matches!(error, CassieError::ResourceLimit(ref msg) if msg == "query memory budget exceeded: 128 > 127")
            );
            assert_eq!(ctl.peak_query_memory_bytes(), 0);
        },
    );
}

fn interrupts(runner: &mut CassieStressRunner) {
    for (name, lane) in [
        ("runtime_lane_fast", 1),
        ("runtime_lane_due", DEADLINE_CHECK_LANES),
        ("runtime_lane_expired", 0),
        ("runtime_lane_canceled", 1),
        ("runtime_rest_deadline", 0),
    ] {
        kernel(
            runner,
            name,
            8192,
            || {
                let now = Instant::now();
                let cancellation = QueryCancellationHandle::new();
                if name == "runtime_lane_canceled" {
                    cancellation.cancel();
                }
                let started = if name == "runtime_lane_expired" {
                    now.checked_sub(Duration::from_secs(2))
                        .expect("expired benchmark reference fits")
                } else {
                    now
                };
                QueryExecutionControls::with_cancellation(
                    ExecutionSettings {
                        query_timeout_ms: if name == "runtime_lane_expired" {
                            1_000
                        } else {
                            86_400_000
                        },
                        rest_deadline: (name == "runtime_rest_deadline").then_some(now),
                        ..ExecutionSettings::default()
                    },
                    started,
                    cancellation,
                )
            },
            |ctl| ctl.check_interruption_at(black_box(lane)),
            |ctl, actual| {
                assert_eq!(ctl.deadline_due(lane), lane != 1);
                match name {
                    "runtime_lane_expired" => {
                        assert!(matches!(actual, Err(CassieError::DeadlineExceeded)));
                    }
                    "runtime_lane_canceled" => {
                        assert!(matches!(actual, Err(CassieError::QueryCanceled)));
                    }
                    "runtime_rest_deadline" => {
                        assert!(matches!(actual, Err(CassieError::RestDeadlineExceeded)));
                    }
                    _ => actual.expect("active"),
                }
            },
        );
    }
    kernel(
        runner,
        "runtime_statement_read",
        16_384,
        || StatementReadOwner::new(Arc::new(42_u64)),
        |owner| **owner.downcast_ref::<u64>().expect("read owner"),
        |_, actual| assert_eq!(actual, 42),
    );
    for (name, active) in [("runtime_worker_acquire", 2), ("runtime_worker_denied", 3)] {
        kernel(
            runner,
            name,
            4096,
            || Arc::new(AtomicU64::new(active)),
            |count| WorkerLease::try_acquire(count, 4, 4, 2),
            |count, lease| {
                assert_eq!(
                    lease.as_ref().map(WorkerLease::workers),
                    if active == 2 { Some(2) } else { None }
                );
                drop(lease);
                assert_eq!(count.load(std::sync::atomic::Ordering::Acquire), active);
            },
        );
    }
    kernel(
        runner,
        "runtime_storage_counter",
        8192,
        StatementWork::default,
        |work| work.record_storage(black_box("DATA"), false),
        |work, ()| assert_eq!(work.counts().data_reads, 1),
    );
}

struct Lookup {
    cache: ExecutionResultCache,
    keys: Vec<ExecutionResultCacheKey>,
}

impl Lookup {
    fn new(name: &str) -> Self {
        let cache = ExecutionResultCache::default();
        let result = payload(&controls());
        let count = if matches!(name, "runtime_cache_recent" | "runtime_cache_oldest") {
            128
        } else {
            1
        };
        let resident: Vec<_> = (0..count).map(key).collect();
        for input in &resident {
            let inserted = cache.store(input, result.clone(), settings(), || 1, || 1);
            assert_eq!(inserted.bypass_reason(), None);
        }
        let keys = match name {
            "runtime_cache_miss" => vec![key(1000)],
            "runtime_cache_recent" => vec![key(count - 1)],
            // Each successful lookup moves the oldest entry to the back.
            // Visiting all residents restores insertion order on every cycle.
            _ => resident,
        };
        Self { cache, keys }
    }
}

fn lookups(runner: &mut CassieStressRunner) {
    const OPERATIONS: u64 = 2048;
    for name in [
        "runtime_cache_hit",
        "runtime_cache_miss",
        "runtime_cache_oldest",
        "runtime_cache_recent",
    ] {
        let case = micro(name);
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let hit = name != "runtime_cache_miss";
        should_find_only_resident_keys(&Lookup::new(name), hit);
        let input = Lookup::new(name);
        let case = case
            .parameter("resident_keys", input.cache.size().0.to_string())
            .parameter("standalone_hit", hit.to_string())
            .metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            );
        runner.measure_micro_batch(case, OPERATIONS, || {
            let mut hits = 0;
            for key in input.keys.iter().cycle().take(2048) {
                hits += u64::from(black_box(input.cache.lookup(black_box(key))).is_some());
            }
            assert_eq!(hits, if hit { OPERATIONS } else { 0 });
            OPERATIONS
        });
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    diagnostics(runner);
    columns(runner);
    identities(runner);
    accounting(runner);
    interrupts(runner);
    lookups(runner);
}

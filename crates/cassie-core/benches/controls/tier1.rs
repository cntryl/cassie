//! Request control kernels. One operation is one check, lease, estimate or copy.

use std::hint::black_box;
use std::mem::size_of;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_core::request::{
    accounted::{json, retained},
    text::{copy_text, TextError, TextRequest},
    Interruption, InterruptionError, MemoryBudgetError, MemoryDenialObservation,
    RequestCancellation, RequestMemory, RequestMemoryRefusal,
};
use cassie_core::types::{ArrayDimension, DataType, SqlArray, Value};
use serde_json::Value as Json;

fn should_observe_deadline_and_cancellation_precedence(
    interruption: Interruption<'_>,
    expected: Result<(), InterruptionError>,
) {
    // Arrange
    let handle = interruption.cancellation();
    // Act
    let actual = interruption.check();
    // Assert
    assert_eq!(actual, expected);
    if handle.canceled_by_rest_deadline() {
        assert_eq!(
            Interruption::new(None, handle).check(),
            Err(InterruptionError::Canceled)
        );
    }
}

fn should_release_only_the_admitted_bytes(shared: bool, bytes: usize) {
    // Arrange
    let root = RequestMemory::new(128);
    let owner = tracker(&root, shared);
    // Act
    let lease = owner.reserve(bytes).expect("lease fits");
    // Assert
    assert_eq!(lease.bytes(), bytes);
    for memory in [&owner, &root] {
        assert_eq!(memory.current_bytes(), bytes);
        assert_eq!(memory.peak_bytes(), bytes);
    }
    drop(lease);
    assert_eq!((owner.current_bytes(), root.current_bytes()), (0, 0));
}

#[derive(Clone, Copy)]
enum Refusal {
    Local,
    Shared,
    Overflow,
    Observed,
}

fn should_reject_without_charging_partial_admissions(kind: Refusal) {
    // Arrange
    let (memory, observation) = refusal_tracker(kind);
    let held = memory.reserve(1).expect("hold one");
    let bytes = kind.attempted();
    // Act
    let refusal = memory.reserve_classified(bytes).expect_err("over limit");
    // Assert
    let limit = MemoryBudgetError {
        budget: 128,
        requested: 129,
    };
    let expected = match kind {
        Refusal::Local | Refusal::Observed => RequestMemoryRefusal::LocalLimit(limit),
        Refusal::Shared => RequestMemoryRefusal::Shared(limit),
        Refusal::Overflow => RequestMemoryRefusal::ArithmeticOverflow(MemoryBudgetError {
            budget: 128,
            requested: usize::MAX,
        }),
    };
    assert_eq!(refusal, expected);
    assert_eq!(
        memory.budget_refusal_revision(),
        usize::from(!matches!(kind, Refusal::Overflow))
    );
    if let Some(observer) = observation {
        let denial = observer.snapshot().expect("observed denial");
        assert_eq!(denial.error, limit);
        assert_eq!(
            (
                denial.current,
                denial.attempted,
                denial.peak,
                denial.revision
            ),
            (Some(1), 128, 1, 1)
        );
    }
    assert_eq!((memory.current_bytes(), memory.peak_bytes()), (1, 1));
    drop(held);
    assert_eq!(
        memory
            .reserve(128)
            .expect("rollback restored capacity")
            .bytes(),
        128
    );
}

fn should_charge_an_exposure_only_locally() {
    // Arrange
    let root = RequestMemory::new(128);
    let owner = RequestMemory::with_shared_budget(128, &root);
    let reader = RequestMemory::with_shared_budget(128, &root);
    let payload = owner.reserve(128).expect("payload");
    // Act
    let view = reader
        .reserve_shared_exposure(&payload)
        .expect("view")
        .expect("same pool");
    // Assert
    assert_eq!((reader.current_bytes(), root.current_bytes()), (128, 128));
    drop(view);
    assert_eq!((reader.current_bytes(), root.current_bytes()), (0, 128));
    drop(payload);
    assert_eq!(root.current_bytes(), 0);
}

fn should_count_the_expected_storage<T>(
    value: &T,
    expected: usize,
    estimate: impl Fn(&T) -> Result<usize, cassie_core::request::accounted::AccountingError>,
) {
    // Arrange
    let input = black_box(value);
    // Act
    let bytes = estimate(input).expect("bounded fixture");
    // Assert
    assert_eq!(bytes, expected);
}

fn should_copy_utf8_or_honor_cancellation(
    value: &str,
    cancellation: &RequestCancellation,
    canceled: bool,
) {
    // Arrange
    let memory = RequestMemory::new(value.len());
    let controls = TextRequest::new(Interruption::new(None, cancellation), &memory);
    // Act
    let result = copy_text(value, &controls);
    // Assert
    if canceled {
        assert!(matches!(
            result,
            Err(TextError::Interrupted(InterruptionError::Canceled))
        ));
        assert_eq!(memory.peak_bytes(), 0);
    } else {
        let (copy, lease) = result.expect("copy fits");
        assert_eq!(copy, value);
        assert_eq!(lease.bytes(), value.len());
        assert_eq!(memory.current_bytes(), value.len());
    }
    assert_eq!(memory.current_bytes(), 0);
}

struct Sample {
    case: StressCase,
    started: Instant,
}

impl Sample {
    fn enabled(runner: &CassieStressRunner, name: &str, unit: OperationUnit) -> Option<Self> {
        let case = StressCase::new(name, "micro")
            .runtime_contract(
                FixtureDeclaration::new(
                    FixtureClass::Kernel,
                    0,
                    "tier1_hotpath_request_controls/micro",
                ),
                unit,
            )
            .metadata("validated_micro", "true");
        runner.is_enabled(&case).then(|| Self {
            case,
            started: Instant::now(),
        })
    }

    fn measure<T>(self, runner: &mut CassieStressRunner, count: u64, mut work: impl FnMut() -> T) {
        let case = self.case.metadata(
            "setup_time_ns",
            self.started.elapsed().as_nanos().max(1).to_string(),
        );
        runner.measure_micro_batch(case, count, || {
            for _ in 0..count {
                let _ = black_box(work());
            }
            count
        });
    }
}

fn interruptions(runner: &mut CassieStressRunner) {
    for (name, expected) in [
        ("request_deadline_active", Ok(())),
        (
            "request_deadline_expired",
            Err(InterruptionError::DeadlineExceeded),
        ),
        (
            "request_explicit_cancelled",
            Err(InterruptionError::Canceled),
        ),
        ("request_rest_retired", Ok(())),
    ] {
        let Some(sample) = Sample::enabled(runner, name, OperationUnit::Cancel) else {
            continue;
        };
        let handle = RequestCancellation::new();
        let now = Instant::now();
        let check = match name {
            "request_deadline_active" => {
                Interruption::new(Some(now + Duration::from_hours(24)), &handle)
            }
            "request_deadline_expired" => Interruption::new(Some(now), &handle),
            "request_explicit_cancelled" => {
                handle.cancel();
                Interruption::new(Some(now), &handle)
            }
            _ => {
                assert!(handle.cancel_for_rest_deadline());
                Interruption::new(None, &handle).after_rest_execution()
            }
        };
        should_observe_deadline_and_cancellation_precedence(check, expected);
        sample.measure(runner, 8_192, || black_box(&check).check());
    }
}

fn tracker(root: &RequestMemory, shared: bool) -> RequestMemory {
    if shared {
        RequestMemory::with_shared_budget(256, root)
    } else {
        root.clone()
    }
}

impl Refusal {
    const fn attempted(self) -> usize {
        if matches!(self, Self::Overflow) {
            usize::MAX
        } else {
            128
        }
    }
}

fn refusal_tracker(kind: Refusal) -> (RequestMemory, Option<Arc<MemoryDenialObservation>>) {
    let memory = tracker(&RequestMemory::new(128), matches!(kind, Refusal::Shared));
    let observation = matches!(kind, Refusal::Observed).then(|| {
        let observer = Arc::new(MemoryDenialObservation::default());
        memory.observe_denials(&observer);
        observer
    });
    (memory, observation)
}

fn leases(runner: &mut CassieStressRunner) {
    for (name, shared, bytes) in [
        ("request_zero_lease", false, 0),
        ("request_shared_zero_lease", true, 0),
        ("request_shared_lease", true, 128),
    ] {
        let Some(sample) = Sample::enabled(runner, name, OperationUnit::Request) else {
            continue;
        };
        should_release_only_the_admitted_bytes(shared, bytes);
        let memory = tracker(&RequestMemory::new(128), shared);
        sample.measure(runner, 4_096, || {
            let lease = memory.reserve(black_box(bytes)).expect("admitted");
            lease.bytes()
        });
        assert_eq!((memory.current_bytes(), memory.peak_bytes()), (0, bytes));
    }
    for (name, kind) in [
        ("request_local_refusal", Refusal::Local),
        ("request_shared_refusal", Refusal::Shared),
        ("request_overflow_refusal", Refusal::Overflow),
        ("request_observed_refusal", Refusal::Observed),
    ] {
        let Some(sample) = Sample::enabled(runner, name, OperationUnit::Request) else {
            continue;
        };
        should_reject_without_charging_partial_admissions(kind);
        let (memory, _observer) = refusal_tracker(kind);
        let _held = memory.reserve(1).expect("hold one");
        let bytes = kind.attempted();
        sample.measure(runner, 4_096, || {
            memory
                .reserve_classified(black_box(bytes))
                .expect_err("over limit")
        });
        assert_eq!((memory.current_bytes(), memory.peak_bytes()), (1, 1));
    }
    if let Some(sample) = Sample::enabled(runner, "request_shared_exposure", OperationUnit::Request)
    {
        should_charge_an_exposure_only_locally();
        let root = RequestMemory::new(128);
        let owner = RequestMemory::with_shared_budget(128, &root);
        let reader = RequestMemory::with_shared_budget(128, &root);
        let payload = owner.reserve(128).expect("payload");
        sample.measure(runner, 4_096, || {
            reader
                .reserve_shared_exposure(black_box(&payload))
                .expect("view")
                .expect("same pool")
        });
        assert_eq!((reader.current_bytes(), root.current_bytes()), (0, 128));
    }
}

fn estimate<T>(
    runner: &mut CassieStressRunner,
    name: &str,
    fixture: impl FnOnce() -> (T, usize),
    operation: impl Fn(&T) -> Result<usize, cassie_core::request::accounted::AccountingError>,
) {
    let Some(sample) = Sample::enabled(runner, name, OperationUnit::Operation) else {
        return;
    };
    let (value, expected) = fixture();
    should_count_the_expected_storage(&value, expected, &operation);
    sample.measure(runner, 4_096, || {
        operation(black_box(&value)).expect("bounded fixture")
    });
}

fn estimates(runner: &mut CassieStressRunner) {
    estimate(
        runner,
        "request_retained_inline",
        || (Value::Int64(i64::MAX), 0),
        retained::value_clone_bytes,
    );
    estimate(
        runner,
        "request_retained_array",
        || {
            let text = String::with_capacity(64);
            let bytes = size_of::<ArrayDimension>() + 2 * size_of::<Value>() + text.capacity();
            let array = SqlArray::from_elements(vec![Value::String(text), Value::Null])
                .expect("text array");
            (Value::Array(array), bytes)
        },
        retained::value_clone_bytes,
    );
    estimate(
        runner,
        "request_retained_schema",
        || {
            let ty = DataType::Array(Box::new(DataType::Array(Box::new(DataType::Text))));
            (ty, 2 * size_of::<DataType>())
        },
        retained::data_type_clone_bytes,
    );
    estimate(
        runner,
        "request_lookup_bytes",
        || {
            // 113 entries cross the 7/8 load boundary of a 128-bucket table.
            let bytes = 256 * (size_of::<(String, usize)>() + 1) + 16 * size_of::<usize>() + 904;
            ((113, 904), bytes)
        },
        |&(entries, names)| retained::lookup_bytes(entries, names),
    );
    estimate(
        runner,
        "request_retained_json",
        || {
            let number = "123456789012345678901234567890";
            let children = vec![
                serde_json::json!({}),
                serde_json::from_str(number).expect("number"),
            ];
            // An empty owned map may retain a leaf: eleven slots and a two-word header.
            let leaf = 11 * (size_of::<String>() + size_of::<Json>()) + 2 * size_of::<usize>();
            let bytes =
                (1 + children.capacity()) * size_of::<Json>() + leaf + 64 + 2 * number.len();
            (Json::Array(children), bytes)
        },
        json::retained_bytes,
    );
    estimate(
        runner,
        "request_retained_decoded",
        || {
            let decoded: Json = serde_json::from_str("[{},{},null]").expect("decoded array");
            let bytes = (1 + decoded.as_array().expect("array").capacity()) * size_of::<Json>();
            (decoded, bytes)
        },
        json::retained_decoded_bytes,
    );
    estimate(
        runner,
        "request_retained_payload",
        || {
            // Eleven keys can span an internal root and two children.
            let keys = 'a'..='k';
            let map: serde_json::Map<_, _> =
                keys.map(|key| (key.to_string(), Json::Null)).collect();
            let bytes = size_of::<Json>()
                + 3 * json::JSON_MAP_ENTRY_BYTES
                + map.keys().map(String::capacity).sum::<usize>();
            (Json::Object(map), bytes)
        },
        json::retained_bytes,
    );
    estimate(
        runner,
        "request_serialized_json",
        || {
            let input = serde_json::json!({"quoted":["a\n\"🐈", true, null, 42]});
            let expected = serde_json::to_vec(&input)
                .expect("ordinary serializer")
                .len();
            (input, expected)
        },
        retained::serialized_json_bytes,
    );
}

fn copies(runner: &mut CassieStressRunner) {
    for (name, count) in [
        ("request_copy_short", 2_048),
        ("request_copy_unicode", 256),
        ("request_copy_cancelled", 8_192),
    ] {
        let Some(sample) = Sample::enabled(runner, name, OperationUnit::Operation) else {
            continue;
        };
        let input = if name == "request_copy_unicode" {
            // The 4096-byte chunk boundary splits the four-byte code point.
            format!("{}🐈{}", "x".repeat(4_095), "雪".repeat(2_048))
        } else {
            String::from("copy row 42")
        };
        let handle = RequestCancellation::new();
        let canceled = name == "request_copy_cancelled";
        if canceled {
            handle.cancel();
        }
        should_copy_utf8_or_honor_cancellation(&input, &handle, canceled);
        let memory = RequestMemory::new(input.len());
        let controls = TextRequest::new(Interruption::new(None, &handle), &memory);
        if canceled {
            sample.measure(runner, count, || {
                copy_text(black_box(&input), &controls).expect_err("canceled")
            });
        } else {
            sample.measure(runner, count, || {
                copy_text(black_box(&input), &controls).expect("copy")
            });
        }
        assert_eq!(memory.current_bytes(), 0);
        assert_eq!(memory.peak_bytes(), if canceled { 0 } else { input.len() });
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    interruptions(runner);
    leases(runner);
    estimates(runner);
    copies(runner);
}

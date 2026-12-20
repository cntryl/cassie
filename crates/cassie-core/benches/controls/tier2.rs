//! Complete request accounting operations. One invocation owns one batch.

use std::hint::black_box;
use std::mem::{size_of, size_of_val};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_core::request::{
    accounted::{allocation, retained, Accounted, AccountedVec, AccountingError},
    text::{copy_text, grow_text_vec, TextRequest},
    Interruption, InterruptionError, MemoryBudgetError, RequestCancellation, RequestMemory,
    RequestMemoryReservation,
};
use cassie_core::types::Value;

const TYPICAL: usize = 128;
const CHUNK: usize = 256;
const LIMIT: usize = TYPICAL * CHUNK;

fn should_transfer_siblings_without_double_charging(shared: bool) {
    // Arrange
    let pool = RequestMemory::new(LIMIT);
    let memory = if shared {
        RequestMemory::with_shared_budget(LIMIT, &pool)
    } else {
        pool.clone()
    };
    // Act
    let lease = absorb(&memory);
    // Assert
    assert_eq!(lease.bytes(), LIMIT);
    for tracker in [&memory, &pool] {
        assert_eq!(tracker.current_bytes(), LIMIT);
        assert_eq!(tracker.peak_bytes(), LIMIT);
    }
    drop(lease);
    assert_eq!((memory.current_bytes(), pool.current_bytes()), (0, 0));
}

fn should_rollback_nested_growth_before_reusing_capacity(rows: usize) {
    // Arrange
    let limit = rows * CHUNK;
    let root = RequestMemory::new(limit);
    let pool = RequestMemory::with_shared_budget(limit + 1, &root);
    let owner = RequestMemory::with_shared_budget(limit + 1, &pool);
    // Act
    let (lease, refused) = lifecycle(&owner, rows);
    // Assert
    assert_eq!(
        refused,
        MemoryBudgetError {
            budget: limit,
            requested: limit + 1
        }
    );
    assert_eq!(lease.bytes(), limit);
    assert_eq!(owner.budget_refusal_revision(), 1);
    for tracker in [&root, &pool, &owner] {
        assert_eq!(tracker.current_bytes(), limit);
        assert_eq!(tracker.peak_bytes(), limit);
    }
    drop(lease);
    assert_eq!(
        [&root, &pool, &owner].map(RequestMemory::current_bytes),
        [0; 3]
    );
}

fn should_clone_values_until_the_next_slot_exceeds_budget(
    values: &[Value],
    bytes: usize,
    deny: bool,
) {
    // Arrange
    let memory = RequestMemory::new(bytes - usize::from(deny));
    // Act
    let (retained, failure) = retain_values(&memory, values);
    // Assert
    let expected = if deny {
        assert_eq!(
            failure,
            Some(MemoryBudgetError {
                budget: bytes - 1,
                requested: bytes
            })
        );
        &values[..values.len() - 1]
    } else {
        assert!(failure.is_none());
        values
    };
    assert_eq!(retained.as_slice(), expected);
    let live = expected.iter().map(inline_and_owned_bytes).sum::<usize>();
    assert_eq!((memory.current_bytes(), memory.peak_bytes()), (live, live));
    assert_eq!(retained.accounted_bytes(), live);
    drop(retained);
    assert_eq!(memory.current_bytes(), 0);
}

fn should_preserve_copied_rows_and_directory(text: &[String], peak: usize) {
    // Arrange
    let memory = RequestMemory::new(peak);
    let handle = RequestCancellation::new();
    // Act
    let (copies, lease) = copy_rows(&memory, &handle, text);
    // Assert
    assert_eq!(copies, text);
    let live = size_of_val(text) + text.iter().map(String::len).sum::<usize>();
    assert_eq!(lease.bytes(), live);
    assert_eq!(memory.current_bytes(), live);
    assert_eq!(memory.peak_bytes(), peak);
    drop((copies, lease));
    assert_eq!(memory.current_bytes(), 0);
}

fn should_admit_both_directories_during_reallocation(rows: usize, peak: usize) {
    // Arrange
    let memory = RequestMemory::new(peak);
    // Act
    let (directory, lease) = grow_directory(&memory, rows);
    // Assert
    assert!(directory.iter().copied().eq(0..rows));
    assert_eq!(lease.bytes(), rows * size_of::<usize>());
    assert_eq!(memory.current_bytes(), lease.bytes());
    assert_eq!(memory.peak_bytes(), peak);
    drop((directory, lease));
    assert_eq!(memory.current_bytes(), 0);
}

fn should_retry_after_releasing_cached_payloads() {
    // Arrange
    let cache = Cache::new();
    // Act
    let lease = cache.replace();
    // Assert
    assert_eq!(lease.bytes(), LIMIT);
    assert!(cache.slot.try_lock().expect("uncontended").is_none());
    assert_eq!(cache.pool.peak_bytes(), LIMIT);
    assert_eq!(cache.pool.current_bytes(), LIMIT);
    assert_eq!(cache.reader.budget_refusal_revision(), 0);
    drop(lease);
    assert_eq!(cache.pool.current_bytes(), 0);
}

fn should_fall_back_for_foreign_payloads() {
    // Arrange
    let data = Exposures::new();
    // Act
    let (views, leases) = data.expose();
    // Assert
    assert_eq!((views.len(), leases.len()), (TYPICAL / 2, TYPICAL / 2));
    assert_eq!(data.reader.current_bytes(), LIMIT);
    assert_eq!(data.pool.current_bytes(), LIMIT);
    drop((views, leases));
    assert_eq!(data.reader.current_bytes(), 0);
    assert_eq!(data.pool.current_bytes(), LIMIT / 2);
}

fn should_signal_then_retire_only_the_rest_timer() {
    // Arrange
    let cancellation = RequestCancellation::new();
    let watched = cancellation.subscribe();
    assert!(!*watched.borrow());
    let phase = Interruption::new(None, &cancellation);
    // Act
    let won = cancellation.cancel_for_rest_deadline();
    let signaled = *watched.borrow();
    let during_sql = phase.check();
    let retired = phase.after_rest_execution();
    let after_sql = retired.check();
    cancellation.cancel();
    // Assert
    assert!(won);
    assert!(signaled);
    assert_eq!(during_sql, Err(InterruptionError::Canceled));
    assert_eq!(after_sql, Ok(()));
    assert_eq!(retired.check(), Err(InterruptionError::Canceled));
    assert!(retired.canceled_after_retired_rest_deadline());
}

fn absorb(memory: &RequestMemory) -> RequestMemoryReservation {
    let mut lease = memory.reserve(CHUNK).expect("initial lease");
    for _ in 1..TYPICAL {
        lease.absorb(lease.try_sibling(CHUNK).expect("sibling"));
    }
    lease
}

fn lifecycle(memory: &RequestMemory, rows: usize) -> (RequestMemoryReservation, MemoryBudgetError) {
    let mut owner = memory.reserve(0).expect("empty owner");
    for index in 0..rows {
        if index % 4 == 0 {
            owner.absorb(owner.try_sibling(CHUNK).expect("sibling"));
        } else {
            owner.try_grow(CHUNK).expect("row");
        }
    }
    let denial = owner.try_grow(1).expect_err("shared limit");
    owner.shrink_to(owner.bytes() - CHUNK);
    owner.try_grow(CHUNK).expect("recovered after rollback");
    (owner, denial)
}

fn inline_and_owned_bytes(value: &Value) -> usize {
    size_of::<Value>()
        + match value {
            Value::String(text) => text.capacity(),
            Value::Int64(_) | Value::Null => 0,
            _ => unreachable!("only text, integers and NULL in this batch"),
        }
}

fn retain_values(
    memory: &RequestMemory,
    values: &[Value],
) -> (AccountedVec<Value>, Option<MemoryBudgetError>) {
    let mut batch = AccountedVec::try_new(memory).expect("empty batch");
    for value in values {
        let variable = retained::value_clone_bytes(value).expect("bounded value");
        match batch.try_push_clone(value, variable) {
            Ok(()) => {}
            Err(AccountingError::Budget(error)) => return (batch, Some(error)),
            Err(error) => panic!("unexpected failure: {error}"),
        }
    }
    (batch, None)
}

fn copy_rows(
    memory: &RequestMemory,
    handle: &RequestCancellation,
    text: &[String],
) -> (Vec<String>, RequestMemoryReservation) {
    let mut copies = Vec::new();
    let mut lease = memory.reserve(0).expect("empty directory");
    let controls = TextRequest::new(Interruption::new(None, handle), memory);
    for row in text {
        grow_text_vec(&mut copies, &mut lease, &controls).expect("grow COPY directory");
        let (copy, charge) = copy_text(row, &controls).expect("copy row");
        lease.absorb(charge);
        copies.push(copy);
    }
    (copies, lease)
}

fn grow_directory(memory: &RequestMemory, rows: usize) -> (Vec<usize>, RequestMemoryReservation) {
    let mut lease = memory.reserve(0).expect("empty directory");
    let mut directory = Vec::new();
    for index in 0..rows {
        allocation::grow_vec(&mut directory, 1, &mut lease).expect("directory fits");
        directory.push(index);
    }
    (directory, lease)
}

struct Cache {
    slot: Arc<Mutex<Option<Accounted<Vec<u8>>>>>,
    pool: RequestMemory,
    reader: RequestMemory,
}

impl Cache {
    fn new() -> Self {
        let pool = RequestMemory::new(LIMIT);
        let slot = Arc::new(Mutex::new(None));
        let optional = Arc::clone(&slot);
        pool.install_pressure_reclaimer(move || {
            optional.try_lock().expect("uncontended").take().is_some()
        });
        let reader = RequestMemory::with_shared_budget(LIMIT, &pool);
        Self { slot, pool, reader }
    }

    fn replace(&self) -> RequestMemoryReservation {
        // A cached row occupies the last chunk of a shared pool. The 128th
        // row needs that space; only its admission may be retried.
        let cached =
            Accounted::try_new(&self.pool, CHUNK, || vec![1_u8; CHUNK]).expect("cache row");
        *self.slot.try_lock().expect("uncontended") = Some(cached);
        absorb(&self.reader)
    }
}

struct Exposures {
    pool: RequestMemory,
    reader: RequestMemory,
    payloads: Vec<RequestMemoryReservation>,
}

impl Exposures {
    fn new() -> Self {
        let pool = RequestMemory::new(LIMIT);
        let local = RequestMemory::with_shared_budget(LIMIT, &pool);
        let foreign = RequestMemory::with_shared_budget(LIMIT, &RequestMemory::new(LIMIT));
        let reader = RequestMemory::with_shared_budget(LIMIT, &pool);
        let payloads = [&local, &foreign]
            .into_iter()
            .cycle()
            .take(TYPICAL)
            .map(|owner| owner.reserve(CHUNK).expect("physical owner"))
            .collect();
        Self {
            pool,
            reader,
            payloads,
        }
    }

    fn expose(
        &self,
    ) -> (
        Vec<cassie_core::request::RequestMemoryExposure>,
        Vec<RequestMemoryReservation>,
    ) {
        let mut views = Vec::with_capacity(TYPICAL / 2);
        let mut leases = Vec::with_capacity(TYPICAL / 2);
        for payload in &self.payloads {
            if let Some(view) = self
                .reader
                .reserve_shared_exposure(payload)
                .expect("reader admission")
            {
                views.push(view);
            } else {
                leases.push(
                    self.reader
                        .reserve(payload.bytes())
                        .expect("foreign payload admission"),
                );
            }
        }
        (views, leases)
    }
}

fn cancel_batch() -> usize {
    (0..TYPICAL)
        .filter(|_| {
            let handle = RequestCancellation::new();
            let watched = handle.subscribe();
            let check = Interruption::new(None, &handle);
            let won = handle.cancel_for_rest_deadline();
            let signaled = *watched.borrow();
            let canceled = check.check();
            let retired = check.after_rest_execution();
            let success = retired.check();
            handle.cancel();
            won && signaled
                && canceled == Err(InterruptionError::Canceled)
                && success.is_ok()
                && retired.check() == Err(InterruptionError::Canceled)
        })
        .count()
}

struct Sample {
    case: StressCase,
    started: Instant,
    rows: usize,
}

impl Sample {
    fn enabled(runner: &CassieStressRunner, name: &str, rows: usize) -> Option<Self> {
        let case = StressCase::new(name, rows.to_string()).runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Subsystem,
                rows,
                "tier2_subsystem_core/request_memory",
            ),
            OperationUnit::Batch,
        );
        runner.is_enabled(&case).then(|| Self {
            case,
            rows,
            started: Instant::now(),
        })
    }

    fn ready(self) -> StressCase {
        self.case.metadata(
            "setup_time_ns",
            self.started.elapsed().as_nanos().max(1).to_string(),
        )
    }

    fn track<T>(
        self,
        runner: &mut CassieStressRunner,
        memory: &RequestMemory,
        peak: usize,
        mut work: impl FnMut() -> T,
    ) {
        // Keep the operation unit as a complete batch at all three scales.
        let invocations = 8_192 / self.rows;
        runner.measure_counted_batch_with_peak(
            self.ready()
                .parameter("budget_bytes", memory.budget().to_string()),
            invocations,
            || {
                drop(black_box(work()));
                1
            },
            || memory.peak_bytes(),
        );
        assert_eq!((memory.current_bytes(), memory.peak_bytes()), (0, peak));
    }
}

fn retained_batch(runner: &mut CassieStressRunner, rows: usize, deny: bool) {
    let name = if deny {
        "denied_values"
    } else {
        "accounted_values"
    };
    let Some(sample) = Sample::enabled(runner, name, rows) else {
        return;
    };
    let values: Vec<_> = (0..rows)
        .map(|index| match index % 16 {
            0 => Value::String("😀".repeat(256)),
            1..=4 => Value::Null,
            5..=12 => Value::Int64(42),
            _ => Value::String("common".to_owned()),
        })
        .collect();
    let bytes: usize = values.iter().map(inline_and_owned_bytes).sum();
    should_clone_values_until_the_next_slot_exceeds_budget(&values, bytes, deny);
    let peak = if deny {
        bytes - inline_and_owned_bytes(&values[rows - 1])
    } else {
        bytes
    };
    let memory = RequestMemory::new(bytes - usize::from(deny));
    sample.track(runner, &memory, peak, || {
        retain_values(&memory, black_box(&values))
    });
}

fn scaled(runner: &mut CassieStressRunner, rows: usize) {
    if let Some(sample) = Sample::enabled(runner, "nested_lease_lifecycle", rows) {
        should_rollback_nested_growth_before_reusing_capacity(rows);
        let limit = rows * CHUNK;
        let root = RequestMemory::new(limit);
        let pool = RequestMemory::with_shared_budget(limit + 1, &root);
        let owner = RequestMemory::with_shared_budget(limit + 1, &pool);
        sample.track(runner, &owner, limit, || lifecycle(&owner, rows));
        for tracker in [&root, &pool] {
            assert_eq!((tracker.current_bytes(), tracker.peak_bytes()), (0, limit));
        }
    }
    retained_batch(runner, rows, false);
    if let Some(sample) = Sample::enabled(runner, "admitted_directory", rows) {
        // The old half-size directory remains live during the final growth.
        let peak = (rows + if rows > 4 { rows / 2 } else { 0 }) * size_of::<usize>();
        should_admit_both_directories_during_reallocation(rows, peak);
        let memory = RequestMemory::new(peak);
        sample.track(runner, &memory, peak, || grow_directory(&memory, rows));
    }
    if let Some(sample) = Sample::enabled(runner, "copy_text_rows", rows) {
        let text: Vec<_> = (0..rows)
            .map(|index| match index % 32 {
                0 => "雪".repeat(1_500),
                1..=8 => String::new(),
                _ => format!("key-{index}"),
            })
            .collect();
        let directory = rows * size_of::<String>();
        let live = directory + text.iter().map(String::len).sum::<usize>();
        let peak = if rows > 4 {
            let halfway = text[..rows / 2].iter().map(String::len).sum::<usize>();
            live.max(directory + directory / 2 + halfway)
        } else {
            live
        };
        should_preserve_copied_rows_and_directory(&text, peak);
        let memory = RequestMemory::new(peak);
        let handle = RequestCancellation::new();
        sample.track(runner, &memory, peak, || {
            copy_rows(&memory, &handle, black_box(&text))
        });
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for rows in [4, TYPICAL, 1_024] {
        scaled(runner, rows);
    }
    for (name, shared) in [("local_absorb", false), ("shared_absorb", true)] {
        let Some(sample) = Sample::enabled(runner, name, TYPICAL) else {
            continue;
        };
        should_transfer_siblings_without_double_charging(shared);
        let pool = RequestMemory::new(LIMIT);
        let memory = if shared {
            RequestMemory::with_shared_budget(LIMIT, &pool)
        } else {
            pool.clone()
        };
        sample.track(runner, &memory, LIMIT, || absorb(&memory));
        assert_eq!((pool.current_bytes(), pool.peak_bytes()), (0, LIMIT));
    }
    retained_batch(runner, TYPICAL, true);
    if let Some(sample) = Sample::enabled(runner, "cache_reclaim", TYPICAL) {
        should_retry_after_releasing_cached_payloads();
        let cache = Cache::new();
        sample.track(runner, &cache.pool, LIMIT, || cache.replace());
        assert_eq!(cache.reader.budget_refusal_revision(), 0);
    }
    if let Some(sample) = Sample::enabled(runner, "exposure_fallback", TYPICAL) {
        should_fall_back_for_foreign_payloads();
        let data = Exposures::new();
        sample.track(runner, &data.reader, LIMIT, || data.expose());
        assert_eq!(data.pool.current_bytes(), LIMIT / 2);
    }
    if let Some(sample) = Sample::enabled(runner, "cancellation_lifecycle", TYPICAL) {
        should_signal_then_retire_only_the_rest_timer();
        assert_eq!(cancel_batch(), TYPICAL);
        runner.measure_counted_batch(sample.ready(), 16, || {
            assert_eq!(black_box(cancel_batch()), TYPICAL);
            1
        });
    }
}

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::request::{Interruption, InterruptionError, RequestCancellation, RequestMemory};

const RESERVATIONS_PER_SAMPLE: u64 = 256;
const CANCELLATION_CHECKS_PER_SAMPLE: u64 = 256;
const RESERVATION_BYTES: usize = 128;

#[path = "controls/tier1.rs"]
mod controls;
#[path = "values/tier1.rs"]
mod values;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_request_controls",
    );
    let memory_case = stress::StressCase::new("request_memory_reserve_release", "micro")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_request_controls/micro",
            ),
            stress::OperationUnit::Request,
        );
    if runner.is_enabled(&memory_case) {
        let setup_started = Instant::now();
        should_charge_only_live_reservations();
        let memory = RequestMemory::new(RESERVATION_BYTES);
        runner.measure_micro_batch(
            memory_case
                .metadata(
                    "setup_time_ns",
                    setup_started.elapsed().as_nanos().max(1).to_string(),
                )
                .parameter("reservation_bytes", RESERVATION_BYTES.to_string()),
            RESERVATIONS_PER_SAMPLE,
            || {
                let mut reserved_bytes = 0_usize;
                for _ in 0..RESERVATIONS_PER_SAMPLE {
                    let reservation = memory
                        .reserve(RESERVATION_BYTES)
                        .expect("reservation fits configured request budget");
                    reserved_bytes = reserved_bytes.saturating_add(reservation.bytes());
                    drop(reservation);
                }
                std::hint::black_box(reserved_bytes);
                RESERVATIONS_PER_SAMPLE
            },
        );
    }

    let cancellation_case = stress::StressCase::new("request_cancellation_check", "micro")
        .runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_request_controls/micro",
            ),
            stress::OperationUnit::Cancel,
        )
        .metadata("validated_micro", "true");
    if runner.is_enabled(&cancellation_case) {
        let setup_started = Instant::now();
        let cancellation = RequestCancellation::new();
        verify_cancellation_check_kernel(&cancellation);
        runner.measure_micro_batch(
            cancellation_case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            CANCELLATION_CHECKS_PER_SAMPLE,
            || successful_cancellation_checks(&cancellation),
        );
    }
    controls::run(&mut runner);
    values::run(&mut runner);
    runner.finish();
}

fn successful_cancellation_checks(cancellation: &RequestCancellation) -> u64 {
    let interruption = Interruption::new(None, std::hint::black_box(cancellation));
    (0..CANCELLATION_CHECKS_PER_SAMPLE)
        .map(|_| u64::from(interruption.check().is_ok()))
        .sum()
}

fn verify_cancellation_check_kernel(active: &RequestCancellation) {
    // Arrange: use independent real handles and never cancel the measured one.
    let canceled = RequestCancellation::new();
    canceled.cancel();

    // Act: use the same count that the timed callback returns.
    let active_count = successful_cancellation_checks(active);
    let canceled_count = successful_cancellation_checks(&canceled);

    // Assert
    assert_eq!(
        Interruption::new(None, active).check(),
        Ok(()),
        "the measured handle starts active",
    );
    assert_eq!(
        Interruption::new(None, &canceled).check(),
        Err(InterruptionError::Canceled),
        "the adverse control reports explicit cancellation",
    );
    assert_eq!(
        active_count, CANCELLATION_CHECKS_PER_SAMPLE,
        "every active cancellation check succeeds",
    );
    assert_eq!(
        canceled_count, 0,
        "the check kernel observes the canceled handle",
    );
}

fn should_charge_only_live_reservations() {
    // Arrange
    let memory = RequestMemory::new(RESERVATION_BYTES);
    // Act
    let lease = memory.reserve(RESERVATION_BYTES).expect("reservation fits");
    // Assert
    assert_eq!(memory.current_bytes(), RESERVATION_BYTES);
    assert!(memory.reserve(1).is_err());
    drop(lease);
    assert_eq!(memory.current_bytes(), 0);
}

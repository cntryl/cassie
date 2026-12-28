use super::{classification, Crossing};
use std::time::Duration;

/// Refs #1614.
#[test]
fn should_detect_a_slow_statement_regardless_of_its_sampling_decision() {
    // Arrange
    let threshold = Duration::from_millis(5);
    let times = [4, 5, 6].map(Duration::from_millis);

    // Act
    let sampled = times.map(|elapsed| classification(Some(threshold), elapsed, true));
    let unsampled = times.map(|elapsed| classification(Some(threshold), elapsed, false));
    let disabled = classification(None, times[2], false);

    // Assert
    assert_eq!(sampled, [Crossing::None, Crossing::Event, Crossing::Event]);
    assert_eq!(
        unsampled,
        [Crossing::None, Crossing::LinkedRoot, Crossing::LinkedRoot]
    );
    assert_eq!(disabled, Crossing::None);
}

/// Refs #1614.
#[test]
fn should_exclude_following_work_before_finishing_a_held_statement() {
    // Arrange
    let start = std::time::Instant::now();
    let response = start + Duration::from_millis(3);
    let next_work_finished = start + Duration::from_millis(50);
    let mut first = super::StatementElapsed::new(start);
    let mut second = super::StatementElapsed::new(response);
    first.stop(response);
    second.stop(next_work_finished);

    // Act
    let superseded = first.elapsed(next_work_finished);
    second.resume(start + Duration::from_millis(100));
    let committed = second.elapsed(start + Duration::from_millis(104));

    // Assert
    assert_eq!(superseded, Duration::from_millis(3));
    assert_eq!(committed, Duration::from_millis(51));
}

// The wire fixture runs on one current-thread executor. Other tests and
// worker threads retain their normal threshold and clock.
pub(crate) struct TestReceipt {
    pub(crate) trace_id: [u8; 16],
    pub(crate) span_id: [u8; 8],
    pub(crate) millis: f64,
}

struct Policy {
    threshold: Duration,
    elapsed: Duration,
    receipt: Option<TestReceipt>,
}

std::thread_local! {
    static POLICY: std::cell::RefCell<Option<Policy>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct TestClock;

impl TestClock {
    pub(crate) fn receipt(self) -> TestReceipt {
        let receipt = POLICY.with_borrow_mut(|state| {
            state
                .as_mut()
                .expect("active test clock")
                .receipt
                .take()
                .expect("statement completion")
        });
        drop(self);
        receipt
    }
}

impl Drop for TestClock {
    fn drop(&mut self) {
        POLICY.with_borrow_mut(|state| *state = None);
    }
}

pub(crate) fn test_clock(threshold: Duration, elapsed: Duration) -> TestClock {
    POLICY.with_borrow_mut(|state| {
        assert!(state.is_none());
        *state = Some(Policy {
            threshold,
            elapsed,
            receipt: None,
        });
    });
    TestClock
}

pub(super) fn policy() -> Option<(Duration, Duration)> {
    POLICY.with_borrow(|state| {
        state
            .as_ref()
            .map(|policy| (policy.threshold, policy.elapsed))
    })
}

pub(super) fn completed(context: &opentelemetry::trace::SpanContext, millis: f64) {
    POLICY.with_borrow_mut(|state| {
        if let Some(policy) = state {
            assert!(policy.receipt.is_none(), "duplicate statement completion");
            policy.receipt = Some(TestReceipt {
                trace_id: context.trace_id().to_bytes(),
                span_id: context.span_id().to_bytes(),
                millis,
            });
        }
    });
}

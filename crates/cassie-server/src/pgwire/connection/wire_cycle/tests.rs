use super::{Cycle, PgwireCycleProtocol};
use std::time::{Duration, Instant};

/// Refs #1864
#[test]
fn should_partition_the_wire_cycle_at_dispatcher_boundaries() {
    // Arrange
    let start = Instant::now();
    let at = |nanos| start + Duration::from_nanos(nanos);
    let mut cycle = Cycle::new(PgwireCycleProtocol::Prepared, start);

    // Act
    cycle.worker_returned(at(11));
    cycle.delivery_returned(at(18));
    let sample = cycle.sample(at(26), at(29)).expect("complete cycle");

    // Assert
    assert_eq!(sample.decode_to_worker_return_ns, 11);
    assert_eq!(sample.worker_return_to_delivery_ns, 7);
    assert_eq!(sample.delivery_to_ready_write_ns, 8);
    assert_eq!(sample.ready_write_to_flush_ns, 3);
    assert_eq!(sample.decode_to_ready_flush_ns, 29);
}

/// Refs #1864
#[test]
fn should_reject_a_cycle_missing_the_delivery_return() {
    // Arrange
    let start = Instant::now();
    let mut cycle = Cycle::new(PgwireCycleProtocol::Simple, start);
    cycle.worker_returned(start);

    // Act
    let sample = cycle.sample(start, start);

    // Assert
    assert_eq!(sample.map(|_| ()), None);
}

/// Refs #1864
#[test]
fn should_classify_a_frontend_read_that_yields() {
    use std::future::{poll_fn, Future};
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    // Arrange
    let start = Instant::now();
    let mut cycle = Some(Cycle::new(PgwireCycleProtocol::Prepared, start));
    let mut yielded = false;
    let input = poll_fn(|_| {
        if yielded {
            Poll::Ready(42)
        } else {
            yielded = true;
            Poll::Pending
        }
    });
    let mut task = Context::from_waker(Waker::noop());

    // Act
    let (first, second) = {
        let mut read = pin!(super::observe_frontend(&mut cycle, input));
        let first = read.as_mut().poll(&mut task);
        (first, read.as_mut().poll(&mut task))
    };

    // Assert
    assert_eq!(first, Poll::Pending);
    assert_eq!(second, Poll::Ready(42));
    let cycle = cycle.expect("active cycle");
    assert_eq!(cycle.frontend_pending_reads, 1);
    assert_eq!(cycle.frontend_buffered_reads, 0);
}

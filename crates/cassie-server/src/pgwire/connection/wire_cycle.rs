//! Feature-only observations within one connection's decoded request cycle.

use std::future::{poll_fn, Future};
use std::pin::pin;
use std::time::{Duration, Instant};

use super::{state::SessionState, write_ready_for_query, AsyncWrite, CassieSession};
use crate::runtime::{PgwireCycleProtocol, PgwireCycleSample, RuntimeState};

#[cfg(test)]
#[path = "wire_cycle/tests.rs"]
mod tests;

#[derive(Debug)]
pub(super) struct Cycle {
    protocol: PgwireCycleProtocol,
    decoded: Instant,
    worker: Option<Instant>,
    delivered: Option<Instant>,
    duplicate_boundary: bool,
    frontend_buffered_reads: u64,
    frontend_buffered_elapsed_ns: u64,
    frontend_pending_reads: u64,
    frontend_pending_elapsed_ns: u64,
}

impl Cycle {
    fn new(protocol: PgwireCycleProtocol, decoded: Instant) -> Self {
        Self {
            protocol,
            decoded,
            worker: None,
            delivered: None,
            duplicate_boundary: false,
            frontend_buffered_reads: 0,
            frontend_buffered_elapsed_ns: 0,
            frontend_pending_reads: 0,
            frontend_pending_elapsed_ns: 0,
        }
    }

    fn worker_returned(&mut self, now: Instant) {
        self.duplicate_boundary |= self.worker.replace(now).is_some();
    }

    fn delivery_returned(&mut self, now: Instant) {
        self.duplicate_boundary |= self.delivered.replace(now).is_some();
    }

    fn sample(&self, ready_write: Instant, flushed: Instant) -> Option<PgwireCycleSample> {
        if self.duplicate_boundary {
            return None;
        }
        let worker = self.worker?;
        let delivered = self.delivered?;
        Some(PgwireCycleSample {
            decode_to_worker_return_ns: ns(worker.checked_duration_since(self.decoded)?),
            worker_return_to_delivery_ns: ns(delivered.checked_duration_since(worker)?),
            delivery_to_ready_write_ns: ns(ready_write.checked_duration_since(delivered)?),
            ready_write_to_flush_ns: ns(flushed.checked_duration_since(ready_write)?),
            decode_to_ready_flush_ns: ns(flushed.checked_duration_since(self.decoded)?),
            frontend_buffered_reads: self.frontend_buffered_reads,
            frontend_buffered_elapsed_ns: self.frontend_buffered_elapsed_ns,
            frontend_pending_reads: self.frontend_pending_reads,
            frontend_pending_elapsed_ns: self.frontend_pending_elapsed_ns,
        })
    }
}

fn ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

pub(super) fn begin(
    active: &mut Option<Cycle>,
    runtime: &RuntimeState,
    protocol: PgwireCycleProtocol,
) {
    if let Some(cycle) = active {
        cycle.duplicate_boundary = true;
    } else {
        *active = Some(Cycle::new(protocol, Instant::now()));
        runtime.record_pgwire_cycle_start(protocol);
    }
}

pub(super) fn abandon(active: &mut Option<Cycle>, runtime: &RuntimeState) {
    if let Some(cycle) = active.take() {
        runtime.record_pgwire_cycle(cycle.protocol, None);
    }
}

pub(super) fn worker_returned(active: &mut Option<Cycle>) {
    if let Some(cycle) = active {
        cycle.worker_returned(Instant::now());
    }
}

pub(super) fn delivery_returned(active: &mut Option<Cycle>) {
    if let Some(cycle) = active {
        cycle.delivery_returned(Instant::now());
    }
}

/// Each follow-on read is either ready on its first poll or includes a pending
/// wait. The interval is measured once even if the future yields repeatedly.
pub(super) async fn observe_frontend<T>(
    active: &mut Option<Cycle>,
    read: impl Future<Output = T>,
) -> T {
    let Some(cycle) = active else {
        return read.await;
    };
    let started = Instant::now();
    let mut read = pin!(read);
    let mut pending = false;
    let result = poll_fn(|cx| {
        let result = read.as_mut().poll(cx);
        pending |= result.is_pending();
        result
    })
    .await;
    let elapsed = ns(started.elapsed());
    if pending {
        cycle.frontend_pending_reads = cycle.frontend_pending_reads.saturating_add(1);
        cycle.frontend_pending_elapsed_ns =
            cycle.frontend_pending_elapsed_ns.saturating_add(elapsed);
    } else {
        cycle.frontend_buffered_reads = cycle.frontend_buffered_reads.saturating_add(1);
        cycle.frontend_buffered_elapsed_ns =
            cycle.frontend_buffered_elapsed_ns.saturating_add(elapsed);
    }
    result
}

pub(super) async fn write_ready(
    write_half: &mut (impl AsyncWrite + Unpin),
    session: &CassieSession,
    state: &mut SessionState,
    runtime: &RuntimeState,
) -> std::io::Result<()> {
    let Some(cycle) = state.wire_cycle.take() else {
        return write_ready_for_query(write_half, session).await;
    };
    let ready_write = Instant::now();
    let result = write_ready_for_query(write_half, session).await;
    let sample = if result.is_ok() {
        cycle.sample(ready_write, Instant::now())
    } else {
        None
    };
    runtime.record_pgwire_cycle(cycle.protocol, sample);
    result
}

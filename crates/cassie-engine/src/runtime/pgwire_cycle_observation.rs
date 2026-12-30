//! Fixed-label pgwire cycle totals for the observation build.

use serde::Serialize;

use super::RuntimeState;

#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub enum PgwireCycleProtocol {
    Simple,
    Prepared,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct PgwireCycleSample {
    pub decode_to_worker_return_ns: u64,
    pub worker_return_to_delivery_ns: u64,
    pub delivery_to_ready_write_ns: u64,
    pub ready_write_to_flush_ns: u64,
    pub decode_to_ready_flush_ns: u64,
    pub frontend_buffered_reads: u64,
    pub frontend_buffered_elapsed_ns: u64,
    pub frontend_pending_reads: u64,
    pub frontend_pending_elapsed_ns: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
struct PgwireCycleTotals {
    started: u64,
    completed: u64,
    incomplete: u64,
    #[serde(flatten)]
    sums: PgwireCycleSample,
}

impl PgwireCycleTotals {
    fn record(&mut self, observed: Option<PgwireCycleSample>) {
        let Some(new) = observed else {
            self.incomplete = self.incomplete.saturating_add(1);
            return;
        };
        self.completed = self.completed.saturating_add(1);
        let sums = &mut self.sums;
        sums.decode_to_worker_return_ns = sums
            .decode_to_worker_return_ns
            .saturating_add(new.decode_to_worker_return_ns);
        sums.worker_return_to_delivery_ns = sums
            .worker_return_to_delivery_ns
            .saturating_add(new.worker_return_to_delivery_ns);
        sums.delivery_to_ready_write_ns = sums
            .delivery_to_ready_write_ns
            .saturating_add(new.delivery_to_ready_write_ns);
        sums.ready_write_to_flush_ns = sums
            .ready_write_to_flush_ns
            .saturating_add(new.ready_write_to_flush_ns);
        sums.decode_to_ready_flush_ns = sums
            .decode_to_ready_flush_ns
            .saturating_add(new.decode_to_ready_flush_ns);
        sums.frontend_buffered_reads = sums
            .frontend_buffered_reads
            .saturating_add(new.frontend_buffered_reads);
        sums.frontend_buffered_elapsed_ns = sums
            .frontend_buffered_elapsed_ns
            .saturating_add(new.frontend_buffered_elapsed_ns);
        sums.frontend_pending_reads = sums
            .frontend_pending_reads
            .saturating_add(new.frontend_pending_reads);
        sums.frontend_pending_elapsed_ns = sums
            .frontend_pending_elapsed_ns
            .saturating_add(new.frontend_pending_elapsed_ns);
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Default, Serialize)]
pub struct PgwireCycleObservations {
    simple: PgwireCycleTotals,
    prepared: PgwireCycleTotals,
}

impl PgwireCycleObservations {
    fn protocol_mut(&mut self, protocol: PgwireCycleProtocol) -> &mut PgwireCycleTotals {
        match protocol {
            PgwireCycleProtocol::Simple => &mut self.simple,
            PgwireCycleProtocol::Prepared => &mut self.prepared,
        }
    }
}

impl RuntimeState {
    /// Records a decoded Query or first Bind before dispatch.
    ///
    /// # Panics
    /// Panics if the runtime metrics lock is poisoned.
    #[doc(hidden)]
    pub fn record_pgwire_cycle_start(&self, protocol: PgwireCycleProtocol) {
        let mut metrics = self.metrics.lock().expect("runtime metrics");
        let totals = metrics
            .pgwire
            .wire_cycle_observations
            .protocol_mut(protocol);
        totals.started = totals.started.saturating_add(1);
    }

    /// Publishes the cycle at a successful flush or an incomplete terminal boundary.
    ///
    /// # Panics
    /// Panics if the runtime metrics lock is poisoned.
    #[doc(hidden)]
    pub fn record_pgwire_cycle(
        &self,
        protocol: PgwireCycleProtocol,
        sample: Option<PgwireCycleSample>,
    ) {
        let mut state = self.metrics.lock().expect("runtime metrics");
        state
            .pgwire
            .wire_cycle_observations
            .protocol_mut(protocol)
            .record(sample);
    }
}

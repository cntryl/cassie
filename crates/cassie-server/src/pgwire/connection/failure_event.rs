use super::{CassieSession, PgWireError};
use crate::runtime::RuntimeState;
use opentelemetry::trace::{TraceContextExt as _, TraceId};
use opentelemetry::Context;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const EVENTS_PER_WINDOW: u8 = 64;
static RATE_LIMIT: Mutex<Option<(Instant, u8)>> = Mutex::new(None);

pub(super) struct FailureEvent {
    started: Instant,
    fingerprint: Option<u64>,
    trace_id: Option<TraceId>,
}

impl FailureEvent {
    pub(super) fn start(
        runtime: &RuntimeState,
        fingerprint: impl FnOnce() -> Option<u64>,
        context: impl FnOnce() -> Option<Context>,
    ) -> Option<Self> {
        (runtime.pgwire_log_statement_failures()
            && tracing::enabled!(target: "cassie::pgwire::statement_failure", tracing::Level::WARN))
        .then(|| Self {
            started: Instant::now(),
            fingerprint: fingerprint(),
            trace_id: context().map(|context| context.span().span_context().trace_id()),
        })
    }

    pub(super) fn attach_trace_parent(&mut self, context: &Context) {
        self.trace_id = Some(context.span().span_context().trace_id());
    }

    pub(super) fn emit(
        &self,
        session: &CassieSession,
        boundary: (&'static str, &'static str),
        error: &PgWireError,
    ) {
        if !admit(Instant::now()) {
            return;
        }
        let (operation, phase) = boundary;
        let pid = session.backend_pid();
        tracing::warn!(
            target: "cassie::pgwire::statement_failure",
            sqlstate = error.code,
            elapsed_us = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX),
            operation,
            phase,
            backend_pid = (pid > 0).then_some(pid),
            fingerprint = self.fingerprint,
            trace_id = self.trace_id.map(tracing::field::display),
            "pgwire statement failed"
        );
    }
}

fn admit(now: Instant) -> bool {
    let mut guard = RATE_LIMIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (start, used) = guard.get_or_insert((now, 0));
    if now.saturating_duration_since(*start) >= Duration::from_secs(1) {
        (*start, *used) = (now, 0);
    }
    if *used >= EVENTS_PER_WINDOW {
        return false;
    }
    *used += 1;
    true
}

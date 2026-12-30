//! Bounded observation for the manual mixed-admission benchmark.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;

use super::RuntimeState;

#[cfg(test)]
#[path = "pgwire_admission_probe/tests.rs"]
mod tests;

const OBSERVED_CLIENTS: usize = 8;
const OBSERVED_REQUESTS: usize = 16;

#[derive(Debug, Default)]
pub(crate) struct AdmissionProbe {
    armed: AtomicBool,
    window: Mutex<Option<Arc<Window>>>,
}

#[derive(Debug)]
struct Window {
    pids: [i32; OBSERVED_CLIENTS],
    samples: Mutex<AdmissionCaptureSamples>,
}

#[doc(hidden)]
#[derive(Debug, Serialize)]
pub struct AdmissionCaptureSamples {
    pub backends: [BackendSamples; OBSERVED_CLIENTS],
    pub overflowed: bool,
}

#[doc(hidden)]
#[derive(Debug, Serialize)]
pub struct BackendSamples {
    pub backend_pid: i32,
    pub requests: Vec<RequestSample>,
}

#[doc(hidden)]
#[derive(Debug, Serialize)]
pub struct RequestSample {
    pub ordinal: usize,
    pub admission: Option<AdmissionSample>,
    pub worker: Option<WorkerSample>,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Serialize)]
pub struct AdmissionSample {
    pub queued: bool,
    pub wait_ns: u128,
    pub rewaits: u64,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Serialize)]
pub struct WorkerSample {
    pub inclusive_ns: u128,
    pub feedback: FeedbackSample,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct FeedbackSample {
    pub runtime_lookup: LockSample,
    pub runtime_mutation: LockSample,
    pub pending: LockSample,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct LockSample {
    pub acquisitions: u64,
    pub acquire_ns: u128,
}

impl AdmissionProbe {
    fn arm(&self, pids: [i32; OBSERVED_CLIENTS]) -> Result<AdmissionCapture<'_>, &'static str> {
        if pids
            .iter()
            .enumerate()
            .any(|(index, pid)| *pid <= 0 || pids[..index].contains(pid))
        {
            return Err("admission observation requires distinct positive backend PIDs");
        }
        let mut current = self.window.lock();
        if current.is_some() {
            return Err("admission observation is already armed");
        }
        *current = Some(Arc::new(Window {
            pids,
            samples: Mutex::new(AdmissionCaptureSamples {
                backends: pids.map(|backend_pid| BackendSamples {
                    backend_pid,
                    requests: Vec::with_capacity(OBSERVED_REQUESTS),
                }),
                overflowed: false,
            }),
        }));
        self.armed.store(true, Ordering::Release);
        Ok(AdmissionCapture { probe: Some(self) })
    }

    pub(crate) fn begin(&self, backend_pid: impl FnOnce() -> i32) -> Option<Box<ObservedRequest>> {
        if !self.armed.load(Ordering::Acquire) {
            return None;
        }
        let current = self.window.lock();
        let window = current.as_ref()?;
        let backend_pid = backend_pid();
        let index = window.pids.iter().position(|&pid| pid == backend_pid)?;
        Some(Box::new(ObservedRequest {
            window: Arc::clone(window),
            index,
            admission: None,
            worker: None,
        }))
    }

    fn take_window(&self) -> Option<Arc<Window>> {
        let mut current = self.window.lock();
        self.armed.store(false, Ordering::Release);
        current.take()
    }
}

impl RuntimeState {
    /// Arm one bounded observation of closed-loop pgwire clients.
    ///
    /// # Errors
    /// Returns an error if the backend PIDs are invalid or a capture is active.
    #[doc(hidden)]
    pub fn capture_pgwire_admission(
        &self,
        pids: [i32; OBSERVED_CLIENTS],
    ) -> Result<AdmissionCapture<'_>, &'static str> {
        self.pgwire_admission_probe.arm(pids)
    }

    /// Current pgwire/SQL worker permits, including permits reserved before dispatch.
    #[doc(hidden)]
    #[must_use]
    pub fn current_query_worker_permits(&self) -> u64 {
        self.active_query_permits.load(Ordering::SeqCst)
    }
}

#[doc(hidden)]
#[must_use]
pub struct AdmissionCapture<'a> {
    probe: Option<&'a AdmissionProbe>,
}

impl AdmissionCapture<'_> {
    /// Detach the observation after all watched requests have returned.
    ///
    /// # Errors
    /// Returns an error if a watched request still owns the capture.
    pub fn finish(mut self) -> Result<AdmissionCaptureSamples, &'static str> {
        let window = self
            .probe
            .take()
            .and_then(AdmissionProbe::take_window)
            .ok_or("admission observation is not active")?;
        let window = Arc::try_unwrap(window).map_err(|_| "observed request still active")?;
        Ok(window.samples.into_inner())
    }
}

impl Drop for AdmissionCapture<'_> {
    fn drop(&mut self) {
        if let Some(probe) = self.probe {
            let _ = probe.take_window();
        }
    }
}

pub(crate) struct ObservedRequest {
    window: Arc<Window>,
    index: usize,
    admission: Option<AdmissionSample>,
    worker: Option<WorkerSample>,
}

impl ObservedRequest {
    pub(crate) fn admitted(&mut self, sample: AdmissionSample) {
        self.admission = Some(sample);
    }

    pub(crate) fn enter_worker(self: Box<Self>) -> WorkerObservation {
        WorkerObservation {
            request: self,
            started: Instant::now(),
            previous: FEEDBACK.with(|slot| slot.replace(Some(FeedbackSample::default()))),
            _thread: PhantomData,
        }
    }
}

impl Drop for ObservedRequest {
    fn drop(&mut self) {
        let mut samples = self.window.samples.lock();
        let requests = &mut samples.backends[self.index].requests;
        if requests.len() == OBSERVED_REQUESTS {
            samples.overflowed = true;
        } else {
            // A watched socket sends its next request after the current reply.
            requests.push(RequestSample {
                ordinal: requests.len() + 1,
                admission: self.admission,
                worker: self.worker,
            });
        }
    }
}

thread_local! {
    static FEEDBACK: Cell<Option<FeedbackSample>> = const { Cell::new(None) };
}

pub(crate) struct WorkerObservation {
    request: Box<ObservedRequest>,
    started: Instant,
    previous: Option<FeedbackSample>,
    _thread: PhantomData<Rc<()>>,
}

impl Drop for WorkerObservation {
    fn drop(&mut self) {
        let inclusive_ns = self.started.elapsed().as_nanos();
        let feedback = FEEDBACK
            .with(|slot| slot.replace(self.previous))
            .unwrap_or_default();
        self.request.worker = Some(WorkerSample {
            inclusive_ns,
            feedback,
        });
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FeedbackLock {
    RuntimeLookup,
    RuntimeMutation,
    Pending,
}

pub(crate) fn measure_feedback_lock<T>(which: FeedbackLock, acquire: impl FnOnce() -> T) -> T {
    let start = FEEDBACK.with(|slot| slot.get().is_some().then(Instant::now));
    let guard = acquire();
    if let Some(start) = start {
        let elapsed = start.elapsed().as_nanos();
        FEEDBACK.with(|active| {
            if let Some(mut sample) = active.get() {
                let lock = match which {
                    FeedbackLock::RuntimeLookup => &mut sample.runtime_lookup,
                    FeedbackLock::RuntimeMutation => &mut sample.runtime_mutation,
                    FeedbackLock::Pending => &mut sample.pending,
                };
                lock.acquisitions += 1;
                lock.acquire_ns += elapsed;
                active.set(Some(sample));
            }
        });
    }
    guard
}

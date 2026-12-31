pub mod accounted;
pub mod control;
pub mod text;

#[cfg(any(test, feature = "request-memory-test-hooks"))]
#[doc(hidden)]
pub mod memory_observation;

macro_rules! observe_memory_operation {
    ($tracker:expr, $operation:ident) => {{
        #[cfg(any(test, feature = "request-memory-test-hooks"))]
        memory_observation::record($tracker, memory_observation::Operation::$operation);
    }};
}

pub use control::ExecutionControl;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Default request budget shared by execution and standalone native owners.
pub const DEFAULT_QUERY_MEMORY_BUDGET_BYTES: usize = 256 * 1024 * 1024;

#[repr(u8)]
enum CancellationState {
    Active,
    Explicit,
    RestDeadline,
    RestDeadlineThenExplicit,
}

impl CancellationState {
    fn began_with_rest_deadline(state: u8) -> bool {
        state == Self::RestDeadline as u8 || state == Self::RestDeadlineThenExplicit as u8
    }
}

/// Shared cancellation state for one request.
#[derive(Debug, Clone)]
pub struct RequestCancellation {
    state: Arc<AtomicU8>,
    signal: tokio::sync::watch::Sender<bool>,
}

impl Default for RequestCancellation {
    fn default() -> Self {
        let (signal, _) = tokio::sync::watch::channel(false);
        Self {
            state: Arc::new(AtomicU8::new(CancellationState::Active as u8)),
            signal,
        }
    }
}

impl RequestCancellation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        let first = self.state.compare_exchange(
            CancellationState::Active as u8,
            CancellationState::Explicit as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        if first == Err(CancellationState::RestDeadline as u8) {
            let _ = self.state.compare_exchange(
                CancellationState::RestDeadline as u8,
                CancellationState::RestDeadlineThenExplicit as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        self.signal.send_replace(true);
    }

    /// Signals the REST timer and reports whether it first canceled the request.
    #[doc(hidden)]
    #[must_use]
    pub fn cancel_for_rest_deadline(&self) -> bool {
        let was_active = self
            .state
            .compare_exchange(
                CancellationState::Active as u8,
                CancellationState::RestDeadline as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        self.signal.send_replace(true);
        was_active
    }

    #[must_use]
    #[inline]
    pub fn is_canceled(&self) -> bool {
        self.state.load(Ordering::Acquire) != CancellationState::Active as u8
    }

    #[doc(hidden)]
    #[must_use]
    pub fn canceled_by_rest_deadline(&self) -> bool {
        CancellationState::began_with_rest_deadline(self.state.load(Ordering::Acquire))
    }

    /// Subscribes to the live request signal, including cancellation that happened earlier.
    #[must_use]
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.signal.subscribe()
    }

    pub async fn wait_canceled(&self) {
        let mut signal = self.subscribe();
        while !*signal.borrow_and_update() {
            if signal.changed().await.is_err() {
                return;
            }
        }
    }

    #[must_use]
    pub fn is_same_request(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    #[must_use]
    pub fn downgrade(&self) -> WeakRequestCancellation {
        WeakRequestCancellation(Arc::downgrade(&self.state))
    }
}

/// Non-retaining request identity probe for lifecycle observations.
#[derive(Debug, Clone)]
pub struct WeakRequestCancellation(std::sync::Weak<AtomicU8>);

impl WeakRequestCancellation {
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.0.strong_count() > 0
    }
}

/// Typed interruption result shared by query engines and retrieval providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptionError {
    Canceled,
    DeadlineExceeded,
}

/// Origin of the effective request deadline.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineOrigin {
    Query,
    Rest,
}

/// A live cancellation borrow and an absolute request deadline.
#[derive(Debug, Clone, Copy)]
pub struct Interruption<'a> {
    deadline: Option<Instant>,
    deadline_origin: DeadlineOrigin,
    observe_rest_timer: bool,
    cancellation: &'a RequestCancellation,
}

impl<'a> Interruption<'a> {
    #[must_use]
    pub const fn new(deadline: Option<Instant>, cancellation: &'a RequestCancellation) -> Self {
        Self {
            deadline,
            deadline_origin: DeadlineOrigin::Query,
            observe_rest_timer: true,
            cancellation,
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn with_deadline_origin(mut self, origin: DeadlineOrigin) -> Self {
        self.deadline_origin = origin;
        self
    }

    /// Keeps the independent deadline and explicit cancellation after SQL succeeds.
    #[doc(hidden)]
    #[must_use]
    pub const fn after_rest_execution(mut self) -> Self {
        self.observe_rest_timer = false;
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn deadline_origin(&self) -> DeadlineOrigin {
        self.deadline_origin
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    #[must_use]
    pub const fn cancellation(&self) -> &'a RequestCancellation {
        self.cancellation
    }

    /// Reports a cancellation that applies to this phase, independent of its deadline.
    #[doc(hidden)]
    #[must_use]
    pub fn is_canceled(&self) -> bool {
        let state = self.cancellation.state.load(Ordering::Acquire);
        self.observes_explicit_cancellation(state) || self.observes_rest_cancellation(state)
    }

    /// Identifies a late explicit cancellation after this phase has retired the REST timer.
    #[doc(hidden)]
    #[must_use]
    pub fn canceled_after_retired_rest_deadline(&self) -> bool {
        !self.observe_rest_timer
            && self.cancellation.state.load(Ordering::Acquire)
                == CancellationState::RestDeadlineThenExplicit as u8
    }

    fn observes_explicit_cancellation(&self, state: u8) -> bool {
        state == CancellationState::Explicit as u8
            || (!self.observe_rest_timer
                && state == CancellationState::RestDeadlineThenExplicit as u8)
    }

    fn observes_rest_cancellation(&self, state: u8) -> bool {
        self.observe_rest_timer && CancellationState::began_with_rest_deadline(state)
    }

    /// Checks whether cancellation or the request deadline has been reached.
    ///
    /// # Errors
    /// Returns [`InterruptionError::Canceled`] for cancellation or
    /// [`InterruptionError::DeadlineExceeded`] when the deadline has passed.
    pub fn check(&self) -> Result<(), InterruptionError> {
        let state = self.cancellation.state.load(Ordering::Acquire);
        if self.observes_explicit_cancellation(state) {
            return Err(InterruptionError::Canceled);
        }
        // A REST timer wakes the worker, whose effective deadline may be earlier.
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(InterruptionError::DeadlineExceeded);
        }
        if self.observes_rest_cancellation(state) {
            return Err(InterruptionError::Canceled);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct RequestMemoryTracker {
    budget: usize,
    // Admission counts pending claims as well as live leases. Only admitted
    // leases contribute to the observable current and peak byte counts.
    used: AtomicUsize,
    admitted: AtomicUsize,
    peak: AtomicUsize,
    budget_refusals: AtomicUsize,
    shared: Option<Arc<RequestMemoryTracker>>,
    pressure_reclaimer: std::sync::OnceLock<MemoryPressureReclaimer>,
    optional_reclaimer: std::sync::OnceLock<MemoryPressureReclaimer>,
    denial: std::sync::OnceLock<std::sync::Mutex<std::sync::Weak<MemoryDenialObservation>>>,
}

struct MemoryPressureReclaimer(Box<dyn Fn() -> bool + Send + Sync>);

impl std::fmt::Debug for MemoryPressureReclaimer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MemoryPressureReclaimer")
    }
}

impl RequestMemoryTracker {
    #[must_use]
    pub fn current_bytes(&self) -> usize {
        observe_memory_operation!(self, StatusLoad);
        if self.shared.is_some() {
            self.admitted.load(Ordering::Acquire)
        } else {
            self.used.load(Ordering::Acquire)
        }
    }

    #[must_use]
    pub fn peak_bytes(&self) -> usize {
        observe_memory_operation!(self, StatusLoad);
        self.peak.load(Ordering::Acquire).max(self.current_bytes())
    }
}

/// Shared atomic accounting for one request's retained-memory leases.
#[derive(Debug, Clone)]
pub struct RequestMemory(Arc<RequestMemoryTracker>);

impl RequestMemory {
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self::new_tracker(budget, None)
    }

    /// Retains a per-owner limit and charges every lease to a shared allowance.
    #[must_use]
    pub fn with_shared_budget(budget: usize, shared: &Self) -> Self {
        Self::new_tracker(budget, Some(Arc::clone(&shared.0)))
    }

    /// Whether the request's leases are charged directly to this shared pool.
    #[must_use]
    #[doc(hidden)]
    pub fn charges_pool(&self, pool: &Self) -> bool {
        self.0
            .shared
            .as_ref()
            .is_some_and(|shared| Arc::ptr_eq(shared, &pool.0))
    }

    fn new_tracker(budget: usize, shared: Option<Arc<RequestMemoryTracker>>) -> Self {
        Self(Arc::new(RequestMemoryTracker {
            budget,
            used: AtomicUsize::new(0),
            admitted: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            budget_refusals: AtomicUsize::new(0),
            shared,
            pressure_reclaimer: std::sync::OnceLock::new(),
            optional_reclaimer: std::sync::OnceLock::new(),
            denial: std::sync::OnceLock::new(),
        }))
    }

    /// Installs a nonblocking reclaimer for optional owners in this pool.
    /// The first installed reclaimer may release leases but must not reserve memory.
    #[doc(hidden)]
    pub fn install_pressure_reclaimer(&self, reclaim: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self
            .0
            .pressure_reclaimer
            .set(MemoryPressureReclaimer(Box::new(reclaim)));
    }

    /// Schedule a second nonblocking, weak reclaimer alongside prepared inputs.
    /// Both reclaimers run on mandatory pressure before the single retry.
    #[doc(hidden)]
    pub fn install_optional_reclaimer(
        &self,
        reclaim: impl Fn(&Self) -> bool + Send + Sync + 'static,
    ) {
        self.0.optional_reclaimer.get_or_init(|| {
            let tracker = self.downgrade();
            MemoryPressureReclaimer(Box::new(move || {
                tracker.upgrade().is_some_and(|owner| reclaim(&Self(owner)))
            }))
        });
    }

    /// Admit optional retention through every ancestor without evicting another
    /// owner or reporting a mandatory refusal when the claim cannot fit.
    #[doc(hidden)]
    #[must_use]
    pub fn reserve_optional(&self, bytes: usize) -> Option<RequestMemoryReservation> {
        if bytes != 0 {
            try_reserve_tracker_memory(&self.0, bytes, Admission::Optional).ok()?;
        }
        Some(RequestMemoryReservation {
            tracker: Arc::clone(&self.0),
            bytes,
        })
    }

    /// Observes final admission errors from this request, including lease growth.
    #[doc(hidden)]
    pub fn observe_denials(&self, observation: &Arc<MemoryDenialObservation>) {
        *self
            .0
            .denial
            .get_or_init(std::sync::Mutex::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(observation);
    }

    /// Changes on a final local or shared lease refusal for this request.
    /// A serial operator can compare revisions across its own fallible work
    /// without replacing the statement's optional diagnostic observer.
    #[must_use]
    #[doc(hidden)]
    pub fn budget_refusal_revision(&self) -> usize {
        observe_memory_operation!(&self.0, StatusLoad);
        self.0.budget_refusals.load(Ordering::Acquire)
    }

    /// Observe whether an optional allocation appears to fit this request and
    /// its shared ancestors, including claims awaiting admission. This can
    /// become stale immediately. A real allocation still requires a lease.
    #[must_use]
    #[doc(hidden)]
    pub fn has_headroom(&self, bytes: usize) -> bool {
        let mut tracker = Some(self.0.as_ref());
        while let Some(current) = tracker {
            observe_memory_operation!(current, StatusLoad);
            if current
                .used
                .load(Ordering::Acquire)
                .checked_add(bytes)
                .is_none_or(|total| total > current.budget)
            {
                return false;
            }
            tracker = current.shared.as_deref();
        }
        true
    }

    /// The bytes that work which can do without them may still take: at most one
    /// part in `share` of the budget, and only from its first half. The request
    /// and its shared ancestors each set this limit, and the smallest counts.
    /// `None` when one of them uses more than half of its budget.
    #[must_use]
    #[doc(hidden)]
    pub fn optional_room(&self, share: usize) -> Option<usize> {
        let mut room = usize::MAX;
        let mut tracker = Some(self.0.as_ref());
        while let Some(current) = tracker {
            observe_memory_operation!(current, StatusLoad);
            let used = current.used.load(Ordering::Acquire);
            let unused_half = (current.budget / 2).checked_sub(used)?;
            room = room.min(unused_half).min(current.budget / share.max(1));
            tracker = current.shared.as_deref();
        }
        Some(room)
    }

    /// Creates a standalone lease, used when a bounded owner outlives its request controls.
    ///
    /// # Errors
    /// Returns the configured budget and required byte count when the lease cannot be admitted.
    #[inline]
    pub fn reserve(&self, bytes: usize) -> Result<RequestMemoryReservation, MemoryBudgetError> {
        self.reserve_classified(bytes)
            .map_err(RequestMemoryRefusal::into_budget_error)
    }

    /// Creates a lease and identifies which admission boundary refused it.
    ///
    /// # Errors
    /// Returns the original accounting error with its refusal boundary.
    #[doc(hidden)]
    #[inline]
    pub fn reserve_classified(
        &self,
        bytes: usize,
    ) -> Result<RequestMemoryReservation, RequestMemoryRefusal> {
        reserve_tracker_memory(&self.0, bytes)?;
        Ok(RequestMemoryReservation {
            tracker: Arc::clone(&self.0),
            bytes,
        })
    }

    /// Admits a local view of a payload already charged to the exact same shared pool.
    /// The caller must retain the physical payload for the lifetime of this exposure.
    /// A caller receiving `None` must use its ordinary allocation budget.
    ///
    /// # Errors
    /// Returns a budget error if the local owner cannot retain the view.
    #[doc(hidden)]
    pub fn reserve_shared_exposure(
        &self,
        payload: &RequestMemoryReservation,
    ) -> Result<Option<RequestMemoryExposure>, MemoryBudgetError> {
        self.reserve_shared_exposure_bytes(payload, payload.bytes)
    }

    /// Admits one view of a composite owner. The caller must pin all its
    /// component leases in the payload's tracker and sum their retained bytes.
    ///
    /// # Errors
    /// Returns a budget error if the local owner cannot retain the view.
    #[doc(hidden)]
    pub fn reserve_shared_exposure_bytes(
        &self,
        payload: &RequestMemoryReservation,
        bytes: usize,
    ) -> Result<Option<RequestMemoryExposure>, MemoryBudgetError> {
        let same_pool = self
            .0
            .shared
            .as_ref()
            .zip(payload.tracker.shared.as_ref())
            .is_some_and(|(left, right)| Arc::ptr_eq(left, right));
        if !same_pool {
            return Ok(None);
        }
        reserve_local_tracker_memory(&self.0, bytes)
            .map_err(RequestMemoryRefusal::into_budget_error)?;
        record_local_admission(&self.0, bytes);
        Ok(Some(RequestMemoryExposure {
            tracker: Arc::clone(&self.0),
            bytes,
        }))
    }

    /// A required page view may displace optional owners on the local tracker.
    /// No physical allocation is repeated or charged to the shared pool.
    ///
    /// # Errors
    /// Returns the local admission error if the view cannot fit after reclamation.
    #[doc(hidden)]
    pub fn reserve_page_exposure(
        &self,
        payload: &RequestMemoryReservation,
        bytes: usize,
    ) -> Result<Option<RequestMemoryExposure>, MemoryBudgetError> {
        let first = self.reserve_shared_exposure_bytes(payload, bytes);
        if first.is_err() && reclaim_optional(&self.0) {
            return self.reserve_shared_exposure_bytes(payload, bytes);
        }
        first
    }

    #[must_use]
    pub fn current_bytes(&self) -> usize {
        self.0.current_bytes()
    }

    #[must_use]
    pub fn peak_bytes(&self) -> usize {
        observe_memory_operation!(&self.0, StatusLoad);
        self.0.peak.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn budget(&self) -> usize {
        self.0.budget
    }

    #[must_use]
    pub fn downgrade(&self) -> std::sync::Weak<RequestMemoryTracker> {
        Arc::downgrade(&self.0)
    }
}

/// Memory budget admission failure with the exact configured and requested sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBudgetError {
    pub budget: usize,
    pub requested: usize,
}

/// The byte accounting at the request boundary when a lease was refused.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct MemoryDenial {
    pub error: MemoryBudgetError,
    pub current: Option<usize>,
    pub attempted: usize,
    pub peak: usize,
    pub revision: usize,
}

/// Fixed-size observation of the last refusal; holds no allocation owner.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct MemoryDenialObservation(std::sync::Mutex<Option<MemoryDenial>>);

impl MemoryDenialObservation {
    #[must_use]
    pub fn snapshot(&self) -> Option<MemoryDenial> {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record(
        &self,
        error: MemoryBudgetError,
        current: Option<usize>,
        attempted: usize,
        peak: usize,
    ) {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let revision = slot.map_or(1, |previous| previous.revision.wrapping_add(1));
        *slot = Some(MemoryDenial {
            error,
            current,
            attempted,
            peak,
            revision,
        });
    }
}

/// The admission boundary that refused a request memory lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum RequestMemoryRefusal {
    LocalLimit(MemoryBudgetError),
    Shared(MemoryBudgetError),
    ArithmeticOverflow(MemoryBudgetError),
}

impl RequestMemoryRefusal {
    #[must_use]
    pub const fn into_budget_error(self) -> MemoryBudgetError {
        match self {
            Self::LocalLimit(error) | Self::Shared(error) | Self::ArithmeticOverflow(error) => {
                error
            }
        }
    }
}

/// Local budget ownership for a view whose backing is charged by a retained physical owner.
#[derive(Debug)]
#[doc(hidden)]
pub struct RequestMemoryExposure {
    tracker: Arc<RequestMemoryTracker>,
    bytes: usize,
}

impl RequestMemoryExposure {
    /// Release local exposure for discarded parts of a still-pinned payload.
    ///
    /// # Panics
    /// Panics if the requested retained size would increase the exposure.
    #[doc(hidden)]
    pub fn shrink_to(&mut self, retained_bytes: usize) {
        assert!(retained_bytes <= self.bytes);
        release_local_tracker_memory(&self.tracker, self.bytes - retained_bytes);
        self.bytes = retained_bytes;
    }
}

impl Drop for RequestMemoryExposure {
    fn drop(&mut self) {
        release_local_tracker_memory(&self.tracker, self.bytes);
    }
}

/// One RAII lease against a request's atomic memory tracker.
#[derive(Debug)]
pub struct RequestMemoryReservation {
    tracker: Arc<RequestMemoryTracker>,
    bytes: usize,
}

impl RequestMemoryReservation {
    /// Creates a lease for a bounded owner that outlives the request.
    ///
    /// # Errors
    /// Returns the accounting error when the requested bytes exceed the budget.
    pub fn independent_budget(budget: usize, bytes: usize) -> Result<Self, MemoryBudgetError> {
        if bytes > budget {
            return Err(MemoryBudgetError {
                budget,
                requested: bytes,
            });
        }
        RequestMemory::new(budget).reserve(bytes)
    }

    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    #[must_use]
    pub fn belongs_to(&self, memory: &RequestMemory) -> bool {
        Arc::ptr_eq(&self.tracker, &memory.0)
    }

    #[must_use]
    pub fn same_tracker(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.tracker, &other.tracker)
    }

    #[must_use]
    pub fn tracker_peak_bytes(&self) -> usize {
        observe_memory_operation!(&self.tracker, StatusLoad);
        self.tracker.peak.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn tracker_used_bytes(&self) -> usize {
        self.tracker.current_bytes()
    }

    /// Reserves another lease against this reservation's shared tracker.
    ///
    /// # Errors
    /// Returns the configured budget and required byte count when the lease cannot be admitted.
    pub fn try_sibling(&self, bytes: usize) -> Result<Self, MemoryBudgetError> {
        reserve_tracker_memory(&self.tracker, bytes)
            .map_err(RequestMemoryRefusal::into_budget_error)?;
        Ok(Self {
            tracker: Arc::clone(&self.tracker),
            bytes,
        })
    }

    /// Transfers a same-tracker lease without changing global accounting.
    ///
    /// # Panics
    /// Panics if `other` belongs to another tracker or the combined byte count overflows.
    pub fn absorb(&mut self, mut other: Self) {
        assert!(Arc::ptr_eq(&self.tracker, &other.tracker));
        self.bytes = self
            .bytes
            .checked_add(other.bytes)
            .expect("admitted memory sum");
        other.bytes = 0;
    }

    /// Reserves additional bytes against the shared tracker.
    ///
    /// # Errors
    /// Returns the configured budget and required byte count when growth cannot be admitted.
    ///
    /// # Panics
    /// Panics if the reservation byte count overflows.
    pub fn try_grow(&mut self, additional_bytes: usize) -> Result<(), MemoryBudgetError> {
        reserve_tracker_memory(&self.tracker, additional_bytes)
            .map_err(RequestMemoryRefusal::into_budget_error)?;
        self.bytes = self
            .bytes
            .checked_add(additional_bytes)
            .expect("reservation growth is bounded by the shared tracker");
        Ok(())
    }

    /// Releases bytes until this lease retains exactly `retained_bytes`.
    ///
    /// # Panics
    /// Panics if `retained_bytes` exceeds the lease's current byte count.
    pub fn shrink_to(&mut self, retained_bytes: usize) {
        assert!(
            retained_bytes <= self.bytes,
            "cannot grow a request memory reservation by shrinking it"
        );
        let released = self.bytes - retained_bytes;
        self.bytes = retained_bytes;
        release_tracker_memory(&self.tracker, released);
    }
}

impl Drop for RequestMemoryReservation {
    #[inline]
    fn drop(&mut self) {
        release_tracker_memory(&self.tracker, self.bytes);
    }
}

fn reserve_tracker_memory(
    tracker: &RequestMemoryTracker,
    bytes: usize,
) -> Result<(), RequestMemoryRefusal> {
    // Empty owners retain the tracker for later growth without charging any budget.
    if bytes == 0 {
        return Ok(());
    }
    try_reserve_tracker_memory(tracker, bytes, Admission::Mandatory).inspect_err(|refusal| {
        if matches!(
            refusal,
            RequestMemoryRefusal::LocalLimit(_) | RequestMemoryRefusal::Shared(_)
        ) {
            observe_memory_operation!(tracker, RefusalUpdate);
            tracker.budget_refusals.fetch_add(1, Ordering::Release);
        }
        if let Some(observation) = tracker.denial.get().and_then(|slot| {
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .upgrade()
        }) {
            let error = refusal.into_budget_error();
            let current = if matches!(refusal, RequestMemoryRefusal::LocalLimit(_)) {
                error.requested.checked_sub(bytes)
            } else {
                None
            };
            observation.record(error, current, bytes, tracker.peak_bytes());
        }
    })
}

#[derive(Clone, Copy)]
enum Admission {
    Mandatory,
    Optional,
}

fn try_reserve_tracker_memory(
    tracker: &RequestMemoryTracker,
    bytes: usize,
    admission: Admission,
) -> Result<(), RequestMemoryRefusal> {
    if let Err(initial) = reserve_local_tracker_memory(tracker, bytes) {
        if matches!(admission, Admission::Optional) {
            return Err(initial);
        }
        if !reclaim_optional(tracker) {
            return Err(initial);
        }
        // Retry the allocation once. No statement work is repeated.
        reserve_local_tracker_memory(tracker, bytes)?;
    }
    if let Some(shared) = &tracker.shared {
        if let Err(error) = try_reserve_tracker_memory(shared, bytes, admission) {
            observe_memory_operation!(tracker, UsedRollback);
            tracker.used.fetch_sub(bytes, Ordering::AcqRel);
            return Err(match error {
                RequestMemoryRefusal::LocalLimit(limit) => RequestMemoryRefusal::Shared(limit),
                other => other,
            });
        }
        // All ancestors admitted this lease. Publish from the root back to the requester.
        record_local_admission(tracker, bytes);
    }
    Ok(())
}

fn reclaim_optional(tracker: &RequestMemoryTracker) -> bool {
    let first = tracker
        .pressure_reclaimer
        .get()
        .is_some_and(|reclaim| (reclaim.0)());
    let second = tracker
        .optional_reclaimer
        .get()
        .is_some_and(|reclaim| (reclaim.0)());
    first || second
}

fn reserve_local_tracker_memory(
    tracker: &RequestMemoryTracker,
    bytes: usize,
) -> Result<(), RequestMemoryRefusal> {
    observe_memory_operation!(tracker, UsedLoad);
    let mut used = tracker.used.load(Ordering::Acquire);
    loop {
        let Some(next) = used.checked_add(bytes) else {
            return Err(RequestMemoryRefusal::ArithmeticOverflow(
                MemoryBudgetError {
                    budget: tracker.budget,
                    requested: usize::MAX,
                },
            ));
        };
        if next > tracker.budget {
            return Err(RequestMemoryRefusal::LocalLimit(MemoryBudgetError {
                budget: tracker.budget,
                requested: next,
            }));
        }
        match tracker
            .used
            .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                observe_memory_operation!(tracker, CasSuccess);
                // The root has no later admission check that can refuse this claim.
                if tracker.shared.is_none() {
                    raise_peak(tracker, next);
                }
                return Ok(());
            }
            Err(actual) => {
                observe_memory_operation!(tracker, CasFailure);
                used = actual;
            }
        }
    }
}

fn record_local_admission(tracker: &RequestMemoryTracker, bytes: usize) {
    observe_memory_operation!(tracker, AdmittedAdd);
    let previous = tracker.admitted.fetch_add(bytes, Ordering::AcqRel);
    raise_peak(tracker, previous + bytes);
}

/// Raises a monotonic peak; a total at or below the observed peak needs no
/// read-modify-write, which keeps steady-state leases off the locked path.
#[inline]
fn raise_peak(tracker: &RequestMemoryTracker, total: usize) {
    observe_memory_operation!(tracker, PeakLoad);
    if total > tracker.peak.load(Ordering::Acquire) {
        observe_memory_operation!(tracker, PeakUpdate);
        tracker.peak.fetch_max(total, Ordering::AcqRel);
    }
}

fn release_local_tracker_memory(tracker: &RequestMemoryTracker, bytes: usize) {
    if tracker.shared.is_some() {
        observe_memory_operation!(tracker, AdmittedSubtract);
        tracker.admitted.fetch_sub(bytes, Ordering::AcqRel);
    }
    observe_memory_operation!(tracker, UsedRelease);
    tracker.used.fetch_sub(bytes, Ordering::AcqRel);
}

#[inline]
fn release_tracker_memory(tracker: &RequestMemoryTracker, bytes: usize) {
    if bytes == 0 {
        return;
    }
    let mut tracker = Some(tracker);
    while let Some(current) = tracker {
        release_local_tracker_memory(current, bytes);
        tracker = current.shared.as_deref();
    }
}

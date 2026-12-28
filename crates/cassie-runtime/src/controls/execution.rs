use crate::request::RequestControlState;
use crate::statement::{OrderedJoinCounts, OrderedPage, ScalarJoinWork};

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::scan_control::{current_query_scan_control_scope, QueryScanControlScope};
use super::test_pause::aggregate::QueryAggregateTestPause;
use super::test_pause::copy::{CopyTestPause, CopyTestPauseGuard};
use super::test_pause::scoring::{QueryScoringTestBoundary, ScoringTestPause};
use super::test_pause::QueryTestPause;
use super::{ExecutionSettings, StatementReadOwner, StatementWork};
use crate::CassieError;
use cassie_core::request::{
    DeadlineOrigin, Interruption, InterruptionError, MemoryBudgetError, RequestCancellation,
    RequestMemory, RequestMemoryReservation,
};

#[derive(Debug, Clone)]
pub struct QueryCancellationHandle(
    pub(super) RequestCancellation,
    pub(super) Option<Arc<QueryScanControlScope>>,
    pub(super) Option<Arc<QueryTestPause>>,
    pub(super) Option<Arc<QueryAggregateTestPause>>,
);

impl Default for QueryCancellationHandle {
    fn default() -> Self {
        Self(
            RequestCancellation::new(),
            current_query_scan_control_scope(),
            super::test_pause::sleep::take_next_query_pause()
                .or_else(super::test_pause::regex::take_next_query_pause),
            None,
        )
    }
}

impl QueryCancellationHandle {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn request_cancellation(&self) -> &RequestCancellation {
        &self.0
    }

    pub fn attach_aggregate_test_pause(&mut self, pause: Arc<QueryAggregateTestPause>) -> bool {
        if self.3.is_some() {
            return false;
        }
        self.3 = Some(pause);
        true
    }

    #[doc(hidden)]
    pub fn pause_after_copy_row_staged(&mut self) -> CopyTestPauseGuard {
        assert!(self.2.is_none(), "COPY test pauses must not be nested");
        let (pause, staged, resume) = CopyTestPause::new();
        let pause = Arc::new(pause);
        self.2 = Some(Arc::new(QueryTestPause::Copy(Arc::clone(&pause))));
        CopyTestPauseGuard::new(Arc::downgrade(&pause), staged, resume)
    }

    #[cfg(test)]
    pub fn attach_copy_test_pause(&mut self, pause: Arc<CopyTestPause>) -> bool {
        if self.2.is_some() {
            return false;
        }
        self.2 = Some(Arc::new(QueryTestPause::Copy(pause)));
        true
    }

    /// Pauses this request once after a candidate is scored and retained.
    /// Install before cloning the handle. Unrelated requests have no pause.
    /// Both endpoints must be serviced; a disconnected or stalled observer fails
    /// the diagnostic query rather than hanging the process indefinitely.
    #[doc(hidden)]
    pub fn pause_after_scored_candidate(
        &mut self,
        boundary: QueryScoringTestBoundary,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (pause, selected, resume) = ScoringTestPause::new(boundary);
        self.2 = Some(Arc::new(QueryTestPause::Scoring(pause)));
        (selected, resume)
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    #[doc(hidden)]
    #[must_use]
    pub fn cancel_for_rest_deadline(&self) -> bool {
        self.0.cancel_for_rest_deadline()
    }

    #[must_use]
    #[inline]
    pub fn is_canceled(&self) -> bool {
        self.0.is_canceled()
    }

    #[doc(hidden)]
    pub async fn wait_canceled(&self) {
        self.0.wait_canceled().await;
    }

    #[must_use]
    pub fn is_same_request(&self, other: &Self) -> bool {
        self.0.is_same_request(&other.0)
    }
}

#[derive(Debug, Clone)]
pub struct QueryExecutionControls {
    pub deadline: Option<Instant>,
    pub max_result_rows: usize,
    pub query_memory_budget_bytes: usize,
    pub cte_recursion_depth: usize,
    pub(super) cancellation: QueryCancellationHandle,
    pub(super) request: RequestControlState,
    pub(super) statement_read: Option<StatementReadOwner>,
    /// Whether the local heap decode boundary retains typed memory failures.
    pub(super) retain_heap_decode_refusal: bool,
    /// The statement's `TimeZone`, `DateStyle` and clocks, shared by clones.
    pub(super) temporal: Arc<parking_lot::RwLock<crate::request::TemporalSlot>>,
}

#[derive(Debug)]
pub struct QueryMemoryReservation {
    core: RequestMemoryReservation,
}

impl QueryMemoryReservation {
    #[must_use]
    pub fn from_core(core: RequestMemoryReservation) -> Self {
        Self { core }
    }

    #[must_use]
    pub fn into_core(self) -> RequestMemoryReservation {
        self.core
    }

    #[must_use]
    pub const fn as_core(&self) -> &RequestMemoryReservation {
        &self.core
    }

    pub const fn as_core_mut(&mut self) -> &mut RequestMemoryReservation {
        &mut self.core
    }

    #[doc(hidden)]
    #[must_use]
    pub fn bytes_for_test(&self) -> usize {
        self.core.bytes()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn belongs_to(&self, controls: &QueryExecutionControls) -> bool {
        self.core.belongs_to(controls.request.memory())
    }

    /// Creates a separate narrow lease against the same query tracker.
    /// # Errors
    ///
    /// Returns a resource-limit error when the shared query budget cannot satisfy the request.
    #[doc(hidden)]
    pub fn try_sibling(&self, bytes: usize) -> Result<Self, CassieError> {
        self.core
            .try_sibling(bytes)
            .map(|core| Self { core })
            .map_err(memory_budget_error)
    }

    #[must_use]
    pub fn shares_tracker(&self, controls: &QueryExecutionControls) -> bool {
        self.core.belongs_to(controls.request.memory())
    }

    /// Transfers an already-live reservation without releasing or reserving its bytes again.
    /// # Panics
    ///
    /// Panics when the reservations belong to different query trackers.
    #[doc(hidden)]
    pub fn absorb(&mut self, other: Self) {
        self.core.absorb(other.core);
    }
    #[must_use]
    #[doc(hidden)]
    pub const fn bytes(&self) -> usize {
        self.core.bytes()
    }

    /// # Errors
    ///
    /// Returns a resource-limit error when the shared query budget cannot satisfy the growth.
    ///
    /// # Panics
    ///
    /// Panics if the shared tracker accepts growth that overflows this reservation. This indicates
    /// an internal accounting invariant violation.
    #[doc(hidden)]
    pub fn try_grow(&mut self, additional_bytes: usize) -> Result<(), CassieError> {
        self.core
            .try_grow(additional_bytes)
            .map_err(memory_budget_error)
    }

    /// # Panics
    ///
    /// Panics when `retained_bytes` exceeds the current reservation.
    #[doc(hidden)]
    pub fn shrink_to(&mut self, retained_bytes: usize) {
        assert!(
            retained_bytes <= self.core.bytes(),
            "cannot grow a query memory reservation by shrinking it"
        );
        self.core.shrink_to(retained_bytes);
    }
}

impl From<RequestMemoryReservation> for QueryMemoryReservation {
    fn from(core: RequestMemoryReservation) -> Self {
        Self::from_core(core)
    }
}

impl QueryExecutionControls {
    #[doc(hidden)]
    pub fn retain_heap_decode_refusal(&mut self) {
        self.retain_heap_decode_refusal = true;
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn retains_heap_decode_refusal(&self) -> bool {
        self.retain_heap_decode_refusal
    }

    /// Reserves an exposure for a shared result payload.
    ///
    /// # Errors
    /// Returns a resource limit or interruption error.
    pub fn reserve_shared_result_exposure(
        &self,
        payload: &QueryMemoryReservation,
    ) -> Result<Option<cassie_core::request::RequestMemoryExposure>, CassieError> {
        self.request
            .memory()
            .reserve_shared_exposure(payload.as_core())
            .map_err(memory_budget_error)
    }

    #[must_use]
    pub fn observe_ordered_join(&self) -> Self {
        Self {
            request: self.request.observe_ordered_join(),
            ..self.clone()
        }
    }

    pub fn record_order_proof(&self, visited: usize, reason: &'static str) {
        self.request.statement().record_order_proof(visited, reason);
    }

    #[must_use]
    pub fn order_proof(&self) -> Option<(usize, &'static str)> {
        self.request.statement().order_proof()
    }

    pub fn record_hybrid_fallback(&self, reason: &'static str) {
        self.request.statement().record_hybrid_fallback(reason);
    }

    #[must_use]
    pub fn hybrid_fallback(&self) -> Option<&'static str> {
        self.request.statement().hybrid_fallback()
    }

    pub fn begin_ordered_page(&self) {
        self.request.statement().begin_ordered_page();
    }

    pub fn record_page_entries(&self, entries: usize) {
        self.request.statement().record_page_entries(entries);
    }

    pub fn record_page_path(&self, path: &'static str, rows: usize, fallback: &'static str) {
        self.request
            .statement()
            .record_page_path(path, rows, fallback);
    }

    /// See [`crate::statement::StatementControlState::record_row_choice`].
    pub fn record_row_choice(&self, table: &str, named: Option<usize>) {
        self.request.statement().record_row_choice(table, named);
    }

    #[must_use]
    pub fn read_named_rows_only(&self, table: &str) -> bool {
        self.request.statement().read_named_rows_only(table)
    }

    #[must_use]
    pub fn named_rows(&self) -> usize {
        self.request.statement().named_rows()
    }

    #[must_use]
    pub fn ordered_page(&self) -> Option<OrderedPage> {
        self.request.statement().ordered_page()
    }

    pub fn record_column_vector_top_k(&self) {
        self.request.statement().record_column_vector_top_k();
    }

    #[must_use]
    pub fn column_vector_top_k_executed(&self) -> bool {
        self.request.statement().column_vector_top_k_executed()
    }

    pub fn record_ordered_join(&self, counts: OrderedJoinCounts) {
        self.request.statement().record_ordered_join(counts);
    }

    #[must_use]
    pub fn ordered_join_counts(&self) -> Option<OrderedJoinCounts> {
        self.request.statement().ordered_join_counts()
    }

    pub fn record_scalar_join(&self, work: Option<ScalarJoinWork>) {
        self.request.statement().record_scalar_join(work);
    }

    #[must_use]
    pub fn scalar_join_work(&self) -> Option<ScalarJoinWork> {
        self.request.statement().scalar_join_work()
    }

    /// Whether a test pause waits on each retained aggregate input, so an
    /// aggregate loop must reach [`Self::aggregate_input_retained`] per lane.
    #[must_use]
    pub fn pauses_aggregate_input(&self) -> bool {
        self.cancellation.3.is_some()
    }

    /// Services the test pause after aggregate input is retained.
    ///
    /// # Errors
    /// Returns an observer-disconnection or resume-timeout error.
    pub fn aggregate_input_retained(&self) -> Result<(), CassieError> {
        if let Some(pause) = self.cancellation.3.as_deref() {
            pause.reach()?;
        }
        Ok(())
    }

    /// Services the test pause after a sleep function enters.
    ///
    /// # Errors
    /// Returns an observer-disconnection or resume-timeout error.
    pub fn sleep_function_entered(&self) -> Result<(), CassieError> {
        if let Some(QueryTestPause::Sleep(pause)) = self.cancellation.2.as_deref() {
            pause.reach()?;
        }
        Ok(())
    }

    /// Services the test pause after regex search completes.
    ///
    /// # Errors
    /// Returns an observer-disconnection or resume-timeout error.
    pub fn regex_search_completed(&self, matched: bool) -> Result<(), CassieError> {
        if let Some(QueryTestPause::Regex(pause)) = self.cancellation.2.as_deref() {
            pause.reach(matched)?;
        }
        Ok(())
    }

    /// Services the test pause after a scored candidate is retained.
    ///
    /// # Errors
    /// Returns an observer-disconnection or resume-timeout error.
    pub fn scored_candidate(&self, boundary: QueryScoringTestBoundary) -> Result<(), CassieError> {
        if let Some(QueryTestPause::Scoring(pause)) = self.cancellation.2.as_deref() {
            pause.reach(boundary)?;
        }
        Ok(())
    }

    /// Services the test pause after a COPY row is staged.
    ///
    /// # Errors
    /// Returns an observer-disconnection or resume-timeout error.
    pub fn copy_row_staged(&self, ordinal: usize) -> Result<(), CassieError> {
        if let Some(QueryTestPause::Copy(pause)) = self.cancellation.2.as_deref() {
            pause.reach(ordinal)?;
        }
        Ok(())
    }

    /// Checks whether this query's cancellation or deadline has fired.
    ///
    /// # Errors
    ///
    /// Returns the cancellation or deadline error when execution should stop.
    #[doc(hidden)]
    pub fn check_interruption(&self) -> Result<(), CassieError> {
        #[cfg(test)]
        Self::record_deadline_read();
        let interruption = self.interruption();
        interruption
            .check()
            .map_err(|error| Self::map_interruption_error(error, &interruption))
    }

    #[must_use]
    pub fn interruption(&self) -> Interruption<'_> {
        self.request
            .interruption(self.deadline, &self.cancellation.0)
    }

    fn map_interruption_error(
        error: InterruptionError,
        interruption: &Interruption<'_>,
    ) -> CassieError {
        match error {
            InterruptionError::Canceled if interruption.canceled_after_retired_rest_deadline() => {
                CassieError::RestResponseCanceled
            }
            InterruptionError::Canceled => CassieError::QueryCanceled,
            InterruptionError::DeadlineExceeded
                if interruption.deadline_origin() == DeadlineOrigin::Rest =>
            {
                CassieError::RestDeadlineExceeded
            }
            InterruptionError::DeadlineExceeded => CassieError::DeadlineExceeded,
        }
    }

    #[must_use]
    pub fn with_deadline_provenance(&self, error: CassieError) -> CassieError {
        match error {
            CassieError::ExplainReportDeadlineExceeded => CassieError::DeadlineExceeded,
            CassieError::DeadlineExceeded
                if self.interruption().deadline_origin() == DeadlineOrigin::Rest =>
            {
                CassieError::RestDeadlineExceeded
            }
            CassieError::QueryCanceled if self.cancellation.0.canceled_by_rest_deadline() => self
                .check_interruption()
                .err()
                .unwrap_or(CassieError::QueryCanceled),
            error => error,
        }
    }

    #[must_use]
    pub fn rest_explain_report_controls(&self) -> Option<Self> {
        self.request.rest_report_controls().map(|request| Self {
            request,
            ..self.clone()
        })
    }

    pub fn retire_rest_deadline_for_conversion(&mut self) {
        self.request.retire_rest_deadline_for_conversion();
    }

    /// Controls for finishing the answer of a statement that already stored its
    /// change. Neither a deadline nor a cancellation can take the change back,
    /// so neither may report the statement as failed.
    #[must_use]
    pub fn after_publication(&self) -> Self {
        let mut controls = self.clone();
        controls.deadline = None;
        // Not `new`, which would take a test pause armed for the next request.
        controls.cancellation =
            QueryCancellationHandle(RequestCancellation::new(), None, None, None);
        controls.retire_rest_deadline_for_conversion();
        controls
    }

    #[must_use]
    pub fn request_memory(&self) -> &RequestMemory {
        self.request.memory()
    }

    /// The work this statement did, shared by every clone and derivation.
    #[must_use]
    pub fn statement_work(&self) -> &StatementWork {
        self.request.statement().work()
    }

    /// Reserves request-owned memory from the configured query budget.
    ///
    /// # Errors
    /// Returns `CassieError::ResourceLimit` if the requested bytes exceed the
    /// request budget or the reservation cannot be represented.
    pub fn reserve_request_memory(
        &self,
        bytes: usize,
    ) -> Result<RequestMemoryReservation, CassieError> {
        self.request
            .memory()
            .reserve(bytes)
            .map_err(memory_budget_error)
            .map(|reservation| QueryMemoryReservation::from_core(reservation).into_core())
    }
    #[must_use]
    pub fn with_statement_read_owner(&self, owner: Option<StatementReadOwner>) -> Self {
        Self {
            statement_read: owner,
            // Each captured read owns its cache. EXPLAIN observes the whole statement.
            request: self.request.captured_read(),
            ..self.clone()
        }
    }

    #[must_use]
    pub fn statement_read_owner(&self) -> Option<&StatementReadOwner> {
        self.statement_read.as_ref()
    }

    #[must_use]
    pub fn from_limits(limits: impl Into<ExecutionSettings>, started_at: Instant) -> Self {
        Self::with_cancellation(limits, started_at, QueryCancellationHandle::new())
    }

    #[must_use]
    pub fn with_cancellation(
        limits: impl Into<ExecutionSettings>,
        started_at: Instant,
        cancellation: QueryCancellationHandle,
    ) -> Self {
        let limits = limits.into();
        Self::with_memory(
            limits,
            started_at,
            cancellation,
            RequestMemory::new(limits.query_memory_budget_bytes),
        )
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_memory(
        limits: impl Into<ExecutionSettings>,
        started_at: Instant,
        cancellation: QueryCancellationHandle,
        memory: RequestMemory,
    ) -> Self {
        let limits = limits.into();
        let deadline = if limits.query_timeout_ms == 0 {
            None
        } else {
            started_at
                .checked_add(Duration::from_millis(limits.query_timeout_ms))
                .or(Some(started_at))
        };

        Self {
            statement_read: None,
            retain_heap_decode_refusal: false,
            deadline,
            max_result_rows: limits.max_result_rows,
            query_memory_budget_bytes: limits.query_memory_budget_bytes,
            cte_recursion_depth: limits.cte_recursion_depth,
            cancellation,
            request: RequestControlState::new(memory, limits.rest_deadline),
            temporal: Arc::new(parking_lot::RwLock::new(
                crate::request::TemporalSlot::with_builtin_array_element_oid(
                    limits.builtin_array_element_oid,
                ),
            )),
        }
    }

    /// Runs `visit` with the statement-scoped state slot locked.
    pub fn with_statement_state<R>(
        &self,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        self.request.statement().with_statement_state(visit)
    }

    /// Visits the statement-local expression preparation slot.
    #[doc(hidden)]
    pub fn with_prepared_inputs<R>(
        &self,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        self.request
            .statement()
            .with_prepared_inputs(self.request_memory(), visit)
    }

    pub fn with_typed_predicate_state<R>(
        &self,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        self.request.statement().with_typed_predicate_state(visit)
    }

    /// Installs the statement's temporal session for evaluation and output.
    pub fn install_temporal_session(
        &self,
        session: Arc<cassie_core::types::extended::temporal::TemporalSession>,
        is_posix: bool,
    ) {
        self.temporal.write().install(session, is_posix);
    }

    /// The statement's temporal session, when one was installed.
    #[must_use]
    pub fn temporal_session(
        &self,
    ) -> Option<Arc<cassie_core::types::extended::temporal::TemporalSession>> {
        self.temporal.read().session()
    }

    /// Reports whether a temporal session uses POSIX timezone rules.
    ///
    /// # Errors
    /// Returns an interruption or deadline error while waiting for the slot.
    pub fn temporal_session_is_posix(
        &self,
        session: &cassie_core::types::extended::temporal::TemporalSession,
    ) -> Result<bool, CassieError> {
        loop {
            self.check_interruption()?;
            if let Some(slot) = self.temporal.try_read_for(Duration::from_millis(2)) {
                self.check_interruption()?;
                return Ok(slot.is_posix_for(session));
            }
        }
    }

    /// Returns controls for an input relation that must be fully
    /// materialized, such as a set-operation branch: the result-row cap
    /// applies only to the final result, while the deadline, cancellation and
    /// shared memory budget still apply.
    #[must_use]
    pub fn for_uncapped_input(&self) -> Self {
        Self {
            max_result_rows: usize::MAX,
            ..self.clone()
        }
    }

    #[must_use]
    pub fn query_scan_control_scope(&self) -> Option<&QueryScanControlScope> {
        self.cancellation.1.as_deref()
    }

    #[must_use]
    pub fn for_relational_scalar_cte(&self) -> Self {
        Self {
            request: self.request.for_relational_scalar_cte(),
            ..self.clone()
        }
    }

    #[must_use]
    pub const fn uses_relational_cte_boundary(&self) -> bool {
        self.request.uses_relational_cte_boundary()
    }

    /// Controls for rows that the statement reads again: a result built with
    /// them keeps a date as a date and an object as its OID.
    #[must_use]
    pub fn for_native_results(&self) -> Self {
        Self {
            request: self.request.for_native_results(),
            ..self.clone()
        }
    }

    #[must_use]
    pub const fn keeps_native_values(&self) -> bool {
        self.request.keeps_native_values()
    }

    #[must_use]
    pub fn is_timed_out(&self) -> bool {
        #[cfg(test)]
        Self::record_deadline_read();
        self.interruption()
            .deadline()
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    #[must_use]
    pub fn is_canceled(&self) -> bool {
        self.interruption().is_canceled()
    }

    /// # Errors
    ///
    /// Returns a resource-limit error when the shared query budget cannot satisfy the request.
    pub fn reserve_query_memory(
        &self,
        bytes: usize,
    ) -> Result<QueryMemoryReservation, CassieError> {
        self.reserve_request_memory(bytes)
            .map(QueryMemoryReservation::from_core)
    }

    #[must_use]
    pub fn peak_query_memory_bytes(&self) -> usize {
        self.request.memory().peak_bytes()
    }

    #[must_use]
    pub fn current_query_memory_bytes(&self) -> usize {
        self.request.memory().current_bytes()
    }
}

impl crate::result::ResultControls for QueryExecutionControls {
    type Error = CassieError;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        QueryExecutionControls::check_interruption(self)
    }

    fn check_interruption_at(&self, lane: usize) -> Result<(), Self::Error> {
        QueryExecutionControls::check_interruption_at(self, lane)
    }

    fn check_canceled(&self) -> Result<(), Self::Error> {
        QueryExecutionControls::check_canceled(self)
    }

    fn request_memory(&self) -> &RequestMemory {
        QueryExecutionControls::request_memory(self)
    }

    fn temporal_session(
        &self,
    ) -> Option<Arc<cassie_core::types::extended::temporal::TemporalSession>> {
        QueryExecutionControls::temporal_session(self)
    }

    fn keeps_native_values(&self) -> bool {
        QueryExecutionControls::keeps_native_values(self)
    }

    fn builtin_array_element_oid(&self, array_oid: u32) -> Option<u32> {
        self.temporal.read().builtin_array_element_oid(array_oid)
    }
}

impl From<crate::result::ResultRenderError> for CassieError {
    fn from(error: crate::result::ResultRenderError) -> Self {
        match error {
            crate::result::ResultRenderError::Accounting(error) => error.into(),
            crate::result::ResultRenderError::ResourceLimit(message) => {
                Self::ResourceLimit(message)
            }
        }
    }
}

fn memory_limit_error(budget: usize, requested: usize) -> CassieError {
    CassieError::ResourceLimit(format!(
        "query memory budget exceeded: {requested} > {budget}"
    ))
}

#[must_use]
pub fn memory_budget_error(error: cassie_core::request::MemoryBudgetError) -> CassieError {
    memory_limit_error(error.budget, error.requested)
}

impl From<MemoryBudgetError> for CassieError {
    fn from(error: MemoryBudgetError) -> Self {
        memory_budget_error(error)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use super::{QueryCancellationHandle, QueryExecutionControls};
    use crate::controls::ExecutionSettings;

    fn controls_with_budget(bytes: usize) -> QueryExecutionControls {
        QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes: bytes,
                ..ExecutionSettings::default()
            },
            Instant::now(),
        )
    }

    #[test]
    fn should_fail_exactly_at_the_query_memory_budget() {
        // Arrange
        let controls = controls_with_budget(8);

        // Act
        let reservation = controls.reserve_query_memory(8);
        let overflow = controls.reserve_query_memory(1);

        // Assert
        assert_eq!(reservation.expect("exact budget").bytes(), 8);
        assert!(overflow.is_err());
    }

    #[test]
    fn should_release_shrunk_query_memory_reservations() {
        // Arrange
        let controls = controls_with_budget(8);
        let mut reservation = controls.reserve_query_memory(8).expect("full budget");

        // Act
        reservation.shrink_to(3);
        let replacement = controls.reserve_query_memory(5);

        // Assert
        assert_eq!(reservation.bytes(), 3);
        assert_eq!(replacement.expect("released budget").bytes(), 5);
    }

    #[test]
    fn should_reject_reservation_growth_given_integer_overflow() {
        // Arrange
        let controls = controls_with_budget(usize::MAX);
        let mut reservation = controls.reserve_query_memory(1).expect("first byte");

        // Act
        let overflow = reservation.try_grow(usize::MAX);

        // Assert
        assert!(overflow.is_err());
        assert_eq!(reservation.bytes(), 1);
    }

    #[test]
    fn should_keep_explain_observation_when_capturing_the_statement_read() {
        // Arrange
        let controls = controls_with_budget(1024);
        controls.with_statement_state(|slot| *slot = Some(Box::new(7_usize)));
        let explain = controls.observe_ordered_join();
        let independent = controls.observe_ordered_join();

        // Act
        let same_cache = explain.with_statement_state(|slot| {
            slot.as_ref()
                .and_then(|value| value.downcast_ref::<usize>())
                .copied()
        });
        let captured = explain.with_statement_read_owner(None);
        let fresh_cache = captured.with_statement_state(|slot| slot.is_none());
        captured.record_order_proof(12, "canonical_timestamp_prefix");

        // Assert
        assert_eq!(same_cache, Some(7));
        assert!(fresh_cache);
        assert_eq!(
            explain.order_proof(),
            Some((12, "canonical_timestamp_prefix"))
        );
        assert_eq!(independent.order_proof(), None);
        assert_eq!(controls.order_proof(), None);
    }

    #[test]
    fn should_observe_cancellation_that_precedes_wait_registration() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let cancellation = QueryCancellationHandle::new();
        cancellation.cancel();

        // Act
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), cancellation.wait_canceled())
                .await
                .expect("preexisting cancellation signal should wake the waiter");
        });

        // Assert
        assert!(cancellation.is_canceled());
    }

    #[test]
    fn should_wake_registered_waiter_when_cancellation_arrives() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let cancellation = QueryCancellationHandle::new();

        // Act
        runtime.block_on(async {
            let waiting = cancellation.clone();
            let mut wait = Box::pin(waiting.wait_canceled());
            tokio::select! {
                biased;
                () = wait.as_mut() => panic!("uncanceled waiter must remain pending"),
                () = tokio::task::yield_now() => {}
            }
            cancellation.cancel();
            tokio::time::timeout(Duration::from_secs(1), wait.as_mut())
                .await
                .expect("registered cancellation waiter should wake");
        });

        // Assert
        assert!(cancellation.is_canceled());
    }

    #[test]
    fn should_retire_cancellation_scope_while_managed_rows_keep_only_memory_alive() {
        // Arrange
        let cancellation = super::QueryCancellationHandle::new();
        let cancellation_owner = cancellation.0.downgrade();
        let controls = QueryExecutionControls::with_cancellation(
            ExecutionSettings::default(),
            Instant::now(),
            cancellation.clone(),
        );
        let tracker = controls.request.memory().downgrade();
        let mut builder = crate::QueryResult::try_builder(&controls).expect("builder");
        builder
            .try_push_column(&crate::ColumnMeta::text("owned"))
            .expect("metadata");
        builder
            .try_push_row(&[
                cassie_core::types::Value::String("variable payload".repeat(32)),
                cassie_core::types::Value::Json(serde_json::json!({"nested": ["retained", 7]})),
                cassie_core::types::Value::Vector(cassie_core::types::Vector::new(vec![0.5; 128])),
            ])
            .expect("variable-width values");
        let rows = builder.finish().expect("result").into_owned_rows();
        let alias = rows.clone();

        // Act
        drop(controls);
        drop(cancellation);
        drop(rows);
        let request_retired = !cancellation_owner.is_alive();
        let memory_live = tracker
            .upgrade()
            .expect("narrow retained tracker")
            .current_bytes();
        let retained_values = alias.as_slice()[0].len();
        drop(alias);
        let tracker_retired = tracker.upgrade().is_none();

        // Assert
        assert!(request_retired);
        assert!(memory_live > 0);
        assert_eq!(retained_values, 3);
        assert!(tracker_retired);
    }
}

//! Request-local controls shared by execution clones and derived reads.
use super::{
    partial_explain::{ExplainPhaseCheckpoint, PartialExplain},
    ExplainPhase,
};
use crate::{statement::StatementControlState, DiagnosticError};
use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestDeadlineState {
    Absent,
    Active,
    Retired,
}

/// Query memory, statement state, and REST deadline policy shared by engine controls.
#[derive(Debug, Clone)]
pub struct RequestControlState {
    rest_deadline_state: RestDeadlineState,
    relational_cte_boundary: bool,
    native_results: bool,
    memory: RequestMemory,
    partial_explain: Option<Arc<PartialExplain>>,
    statement: Arc<StatementControlState>,
}

impl RequestControlState {
    /// Creates request controls for the supplied query memory and optional REST deadline.
    #[must_use]
    pub fn new(memory: RequestMemory, rest_deadline: Option<Instant>) -> Self {
        Self {
            rest_deadline_state: if rest_deadline.is_some() {
                RestDeadlineState::Active
            } else {
                RestDeadlineState::Absent
            },
            relational_cte_boundary: false,
            native_results: false,
            memory,
            partial_explain: None,
            statement: Arc::new(StatementControlState::new(rest_deadline)),
        }
    }

    /// Returns the request memory tracker used by this execution.
    #[must_use]
    pub fn memory(&self) -> &RequestMemory {
        &self.memory
    }

    /// Returns state shared by this statement's control derivations.
    #[must_use]
    pub fn statement(&self) -> &StatementControlState {
        &self.statement
    }

    /// Derives controls that enforce scalar materialization at a relational CTE boundary.
    #[must_use]
    pub fn for_relational_scalar_cte(&self) -> Self {
        Self {
            relational_cte_boundary: true,
            ..self.clone()
        }
    }

    /// Whether this request derivation is at a relational CTE boundary.
    #[must_use]
    pub const fn uses_relational_cte_boundary(&self) -> bool {
        self.relational_cte_boundary
    }

    /// Derives controls whose results keep every value as it is, for rows that
    /// the statement reads again.
    #[must_use]
    pub fn for_native_results(&self) -> Self {
        Self {
            native_results: true,
            ..self.clone()
        }
    }

    /// Whether a result keeps its values instead of the text a client gets.
    #[must_use]
    pub const fn keeps_native_values(&self) -> bool {
        self.native_results
    }

    /// Derives controls with an independent ordered-read observer and shared work counters.
    #[must_use]
    pub fn observe_ordered_join(&self) -> Self {
        Self {
            statement: Arc::new(self.statement.observe_ordered_join()),
            ..self.clone()
        }
    }

    /// Derives controls for a captured read with fresh executor caches.
    #[must_use]
    pub fn captured_read(&self) -> Self {
        Self {
            statement: Arc::new(self.statement.captured_read()),
            ..self.clone()
        }
    }

    /// Creates an observer for partial EXPLAIN ANALYZE memory refusal diagnostics.
    #[must_use]
    pub fn with_partial_explain(&self) -> Self {
        let partial_explain = Arc::new(PartialExplain::default());
        partial_explain.observe_memory(&self.memory);
        Self {
            partial_explain: Some(partial_explain),
            ..self.clone()
        }
    }

    /// Reports the number of input rows when partial EXPLAIN ANALYZE is active.
    #[must_use]
    pub fn explain_input_rows<T>(&self, batches: &[Vec<T>]) -> Option<usize> {
        self.partial_explain
            .as_ref()
            .map(|_| batches.iter().map(Vec::len).sum())
    }

    /// Captures the denial revision before an EXPLAIN operator phase starts.
    #[must_use]
    #[doc(hidden)]
    pub fn begin_explain_phase(&self, phase: ExplainPhase) -> Option<ExplainPhaseCheckpoint> {
        self.partial_explain
            .as_ref()
            .map(|observer| observer.begin_phase(phase))
    }

    /// Records the active EXPLAIN operator phase after a memory-refused operation.
    #[doc(hidden)]
    pub fn record_explain_phase_failure(
        &self,
        checkpoint: ExplainPhaseCheckpoint,
        phase: ExplainPhase,
        completed_input: Option<usize>,
    ) {
        if let Some(observer) = &self.partial_explain {
            observer.record_failure(checkpoint, phase, completed_input);
        }
    }

    /// Builds an EXPLAIN ANALYZE diagnostic for a query-memory refusal, when observed.
    #[must_use]
    pub fn partial_explain_diagnostic(
        &self,
        message: &str,
        fallback_peak_bytes: usize,
    ) -> Option<DiagnosticError> {
        self.partial_explain
            .as_ref()?
            .diagnostic(message, fallback_peak_bytes)
    }

    /// Returns interruption state using the query deadline and this request's REST policy.
    #[must_use]
    pub fn interruption<'a>(
        &self,
        query_deadline: Option<Instant>,
        cancellation: &'a RequestCancellation,
    ) -> Interruption<'a> {
        let query = Interruption::new(query_deadline, cancellation);
        match self.rest_deadline_state {
            RestDeadlineState::Absent => query,
            RestDeadlineState::Active => self
                .statement
                .rest_deadline()
                .filter(|rest| query_deadline.is_none_or(|deadline| *rest <= deadline))
                .map_or(query, |rest| {
                    Interruption::new(Some(rest), cancellation)
                        .with_deadline_origin(cassie_core::request::DeadlineOrigin::Rest)
                }),
            RestDeadlineState::Retired => query.after_rest_execution(),
        }
    }

    /// Returns controls for a response conversion after SQL has retired the REST timer.
    #[must_use]
    pub fn rest_report_controls(&self) -> Option<Self> {
        (self.rest_deadline_state == RestDeadlineState::Active).then(|| {
            let mut report = self.clone();
            report.retire_rest_deadline_for_conversion();
            report
        })
    }

    /// Stops observing the REST timer on this handle while retaining explicit cancellation.
    pub fn retire_rest_deadline_for_conversion(&mut self) {
        if self.rest_deadline_state == RestDeadlineState::Active {
            self.rest_deadline_state = RestDeadlineState::Retired;
        }
    }
}

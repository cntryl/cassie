//! Partial EXPLAIN ANALYZE diagnostics for refused query memory growth.
use crate::DiagnosticError;
use cassie_core::request::{MemoryBudgetError, MemoryDenialObservation, RequestMemory};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The operator phase that was active when query memory was refused.
#[derive(Debug, Clone, Copy)]
pub enum ExplainPhase {
    /// Execution began before the refusal, without a more specific phase.
    Execution,
    /// The left input was being prepared for a runtime join.
    JoinPrepareLeft,
    /// The right input was being prepared for a runtime join.
    JoinPrepareRight,
    /// A runtime join was consuming its inputs.
    JoinExecute,
    /// A runtime join was retaining output rows.
    JoinRetainOutput,
    /// A sort was building or retaining its output.
    Sort,
}

impl ExplainPhase {
    const fn labels(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Execution => ("execution", "unavailable", "unavailable"),
            Self::JoinPrepareLeft => ("join_prepare", "runtime_join", "left"),
            Self::JoinPrepareRight => ("join_prepare", "runtime_join", "right"),
            Self::JoinExecute => ("join_execute", "runtime_join", "unavailable"),
            Self::JoinRetainOutput => ("retained_output", "runtime_join", "unavailable"),
            Self::Sort => ("sort", "sort", "unavailable"),
        }
    }
}

/// Opaque revision checkpoint for one partial EXPLAIN operator phase.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct ExplainPhaseCheckpoint(Option<usize>);

#[derive(Debug, Clone, Copy)]
struct PhaseFailure {
    revision: usize,
    phase: ExplainPhase,
    completed_input: Option<usize>,
}

/// Fixed-size state captured while an EXPLAIN ANALYZE execution is incomplete.
#[derive(Debug, Default)]
pub(super) struct PartialExplain {
    denial: Arc<MemoryDenialObservation>,
    phase: Mutex<Option<PhaseFailure>>,
    execution_started: AtomicBool,
}

impl PartialExplain {
    pub(super) fn observe_memory(&self, memory: &RequestMemory) {
        memory.observe_denials(&self.denial);
    }

    pub(super) fn begin_phase(&self, phase: ExplainPhase) -> ExplainPhaseCheckpoint {
        let revision = self.denial.snapshot().map(|denial| denial.revision);
        if matches!(phase, ExplainPhase::Execution) {
            self.execution_started.store(true, Ordering::Relaxed);
        }
        ExplainPhaseCheckpoint(revision)
    }

    pub(super) fn record_failure(
        &self,
        checkpoint: ExplainPhaseCheckpoint,
        phase: ExplainPhase,
        completed_input: Option<usize>,
    ) {
        let Some(denial) = self.denial.snapshot() else {
            return;
        };
        if Some(denial.revision) == checkpoint.0 {
            return;
        }
        let mut failed = self.phase.lock();
        if failed.is_none_or(|existing| existing.revision != denial.revision) {
            *failed = Some(PhaseFailure {
                revision: denial.revision,
                phase,
                completed_input,
            });
        }
    }

    pub(super) fn diagnostic(
        &self,
        message: &str,
        fallback_peak_bytes: usize,
    ) -> Option<DiagnosticError> {
        let bytes = memory_refusal(message)?;
        let denial = self
            .denial
            .snapshot()
            .filter(|denial| denial.error == bytes);
        let phase = self
            .phase
            .lock()
            .filter(|phase| denial.is_some_and(|denial| phase.revision == denial.revision));
        let (phase_label, operator, side) = phase.map_or(
            if self.execution_started.load(Ordering::Relaxed) {
                ExplainPhase::Execution.labels()
            } else {
                ("pre_operator", "unavailable", "unavailable")
            },
            |failure| failure.phase.labels(),
        );
        let input = decimal(phase.and_then(|failure| failure.completed_input));
        let output = if phase.is_some_and(|failure| {
            matches!(
                failure.phase,
                ExplainPhase::Sort
                    | ExplainPhase::JoinPrepareLeft
                    | ExplainPhase::JoinPrepareRight
                    | ExplainPhase::JoinRetainOutput
            )
        }) {
            "0"
        } else {
            "unavailable"
        };
        let current = decimal(denial.and_then(|denial| denial.current));
        let attempted = decimal(denial.map(|denial| denial.attempted));
        let peak = denial.map_or(fallback_peak_bytes, |denial| denial.peak);
        let detail = format!(
            "EXPLAIN ANALYZE incomplete; phase={phase_label} operator={operator} join_side={side} completed_input_rows={input} completed_output_rows={output} current_bytes={current} request_peak_bytes={peak} attempted_bytes={attempted} requested_total_bytes={} limit_bytes={}",
            bytes.requested, bytes.budget,
        );
        Some(DiagnosticError::new("54000", message.to_owned()).with_detail(detail))
    }
}

fn memory_refusal(message: &str) -> Option<MemoryBudgetError> {
    let (requested, budget) = message
        .strip_prefix("query memory budget exceeded: ")?
        .split_once(" > ")?;
    Some(MemoryBudgetError {
        requested: requested.parse().ok()?,
        budget: budget.parse().ok()?,
    })
}

fn decimal(value: Option<usize>) -> String {
    value.map_or_else(|| "unavailable".into(), |value| value.to_string())
}

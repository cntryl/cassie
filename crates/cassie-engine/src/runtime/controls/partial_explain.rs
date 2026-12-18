use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cassie_core::request::{MemoryBudgetError, MemoryDenialObservation};
use parking_lot::Mutex;

use super::QueryExecutionControls;
use crate::app::CassieError;
use cassie_runtime::DiagnosticError;

#[derive(Debug, Clone, Copy)]
pub(crate) enum ExplainPhase {
    Execution,
    JoinPrepareLeft,
    JoinPrepareRight,
    JoinExecute,
    JoinRetainOutput,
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

#[derive(Debug, Clone, Copy)]
struct PhaseFailure {
    revision: usize,
    phase: ExplainPhase,
    completed_input: Option<usize>,
}

#[derive(Debug, Default)]
pub(super) struct PartialExplain {
    denial: Arc<MemoryDenialObservation>,
    phase: Mutex<Option<PhaseFailure>>,
    execution_started: AtomicBool,
}

impl QueryExecutionControls {
    pub(crate) fn explain_input_rows<T>(&self, batches: &[Vec<T>]) -> Option<usize> {
        self.partial_explain
            .as_ref()
            .map(|_| batches.iter().map(Vec::len).sum())
    }

    pub(crate) fn with_partial_explain<T>(
        &self,
        analyze: bool,
        execute: impl FnOnce(&Self) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        if !analyze {
            return execute(self);
        }
        // Each analysis owns one fixed-size observer in the diagnostics path.
        // Charging it to operator memory would change which requests fit.
        let observed = Self {
            partial_explain: Some(Arc::new(PartialExplain::default())),
            ..self.clone()
        };
        let diagnostics = observed
            .partial_explain
            .as_ref()
            .expect("installed diagnostics");
        self.memory.observe_denials(&diagnostics.denial);
        execute(&observed).map_err(|error| observed.partial_explain_error(diagnostics, error))
    }

    pub(crate) fn with_explain_phase<T, E>(
        &self,
        phase: ExplainPhase,
        completed_input: Option<usize>,
        execute: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let Some(diagnostics) = &self.partial_explain else {
            return execute();
        };
        let before = diagnostics.denial.snapshot().map(|denial| denial.revision);
        if matches!(phase, ExplainPhase::Execution) {
            diagnostics.execution_started.store(true, Ordering::Relaxed);
        }
        execute().inspect_err(|_| {
            let Some(denial) = diagnostics.denial.snapshot() else {
                return;
            };
            if Some(denial.revision) == before {
                return;
            }
            let mut failed = diagnostics.phase.lock();
            if failed.is_none_or(|existing| existing.revision != denial.revision) {
                *failed = Some(PhaseFailure {
                    revision: denial.revision,
                    phase,
                    completed_input,
                });
            }
        })
    }

    fn partial_explain_error(
        &self,
        diagnostics: &PartialExplain,
        error: CassieError,
    ) -> CassieError {
        let CassieError::ResourceLimit(message) = &error else {
            return error;
        };
        let Some(bytes) = memory_refusal(message) else {
            return error;
        };
        let denial = diagnostics
            .denial
            .snapshot()
            .filter(|denial| denial.error == bytes);
        let phase = diagnostics
            .phase
            .lock()
            .filter(|phase| denial.is_some_and(|denial| phase.revision == denial.revision));
        let (phase_label, operator, side) = phase.map_or(
            if diagnostics.execution_started.load(Ordering::Relaxed) {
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
        let peak = denial.map_or_else(|| self.peak_query_memory_bytes(), |denial| denial.peak);
        let detail = format!(
            "EXPLAIN ANALYZE incomplete; phase={phase_label} operator={operator} join_side={side} completed_input_rows={input} completed_output_rows={output} current_bytes={current} request_peak_bytes={peak} attempted_bytes={attempted} requested_total_bytes={} limit_bytes={}",
            bytes.requested, bytes.budget,
        );
        DiagnosticError::new("54000", message.clone())
            .with_detail(detail)
            .into()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use std::time::Instant;

    #[test]
    fn should_preserve_memory_admission_at_the_query_budget_boundary() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1024,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let reserve_through_boundary = |controls: &QueryExecutionControls| {
            let mut owner = controls
                .reserve_query_memory(1024)
                .expect("whole budget fits");
            owner.try_grow(1)
        };

        // Act
        let original = controls.with_partial_explain(false, reserve_through_boundary);
        let observed = controls.with_partial_explain(true, reserve_through_boundary);

        // Assert
        let Err(CassieError::ResourceLimit(original)) = original else {
            panic!("expected original query memory refusal");
        };
        let Err(CassieError::Diagnostic(observed)) = observed else {
            panic!("expected enriched query memory refusal");
        };
        assert_eq!(observed.message, original);
        let detail = observed.detail.expect("partial snapshot");
        assert!(detail.contains("current_bytes=1024"));
        assert!(detail.contains("attempted_bytes=1 requested_total_bytes=1025 limit_bytes=1024"));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_preserve_the_deepest_observed_phase_for_a_denied_growth() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1024,
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );

        // Act
        let failure = controls.with_partial_explain(true, |observed| {
            observed.with_explain_phase(ExplainPhase::Execution, None, || {
                observed.with_explain_phase(ExplainPhase::JoinPrepareRight, Some(3), || {
                    let mut owner = observed.reserve_query_memory(1024)?;
                    owner.try_grow(1)
                })
            })
        });

        // Assert
        let Err(CassieError::Diagnostic(error)) = failure else {
            panic!("expected partial diagnostic");
        };
        assert_eq!(error.sql_state, "54000");
        assert_eq!(error.message, "query memory budget exceeded: 1025 > 1024");
        let detail = error.detail.expect("partial snapshot");
        assert!(detail.contains("phase=join_prepare operator=runtime_join join_side=right"));
        assert!(detail.contains("completed_input_rows=3 completed_output_rows=0"));
        assert!(detail.contains("current_bytes=1024 request_peak_bytes=1024"));
        assert!(detail.contains("attempted_bytes=1 requested_total_bytes=1025 limit_bytes=1024"));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_keep_partial_actuals_isolated_between_executions() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1024,
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );

        // Act
        let details = [ExplainPhase::Sort, ExplainPhase::JoinRetainOutput].map(|phase| {
            let failure = controls.with_partial_explain(true, |observed| {
                observed.with_explain_phase(phase, Some(2), || observed.reserve_query_memory(1025))
            });
            let Err(CassieError::Diagnostic(error)) = failure else {
                panic!("expected partial diagnostic");
            };
            error.detail.expect("partial snapshot")
        });

        // Assert
        assert!(details[0].contains("phase=sort operator=sort"));
        assert!(details[1].contains("phase=retained_output operator=runtime_join"));
        for detail in details {
            assert!(detail.contains("completed_input_rows=2 completed_output_rows=0"));
            assert!(detail.contains("current_bytes=0"));
            assert!(detail.len() <= 512);
        }
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

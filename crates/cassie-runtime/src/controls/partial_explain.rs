use super::QueryExecutionControls;
use crate::request::ExplainPhase;
use crate::CassieError;

impl QueryExecutionControls {
    #[must_use]
    pub fn explain_input_rows<T>(&self, batches: &[Vec<T>]) -> Option<usize> {
        self.request.explain_input_rows(batches)
    }

    /// Runs an execution closure with partial-explain observation.
    ///
    /// # Errors
    /// Returns the closure's `CassieError` or a diagnosed resource limit.
    pub fn with_partial_explain<T>(
        &self,
        analyze: bool,
        execute: impl FnOnce(&Self) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        if !analyze {
            return execute(self);
        }
        let observed = Self {
            request: self.request.with_partial_explain(),
            ..self.clone()
        };
        execute(&observed).map_err(|error| {
            let CassieError::ResourceLimit(message) = &error else {
                return error;
            };
            observed
                .request
                .partial_explain_diagnostic(message, observed.peak_query_memory_bytes())
                .map_or(error, CassieError::from)
        })
    }

    /// Records an explain phase and runs its closure.
    ///
    /// # Errors
    /// Returns the closure's `E` value unchanged.
    pub fn with_explain_phase<T, E>(
        &self,
        phase: ExplainPhase,
        completed_input: Option<usize>,
        execute: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let checkpoint = self.request.begin_explain_phase(phase);
        let result = execute();
        if let (Some(checkpoint), Err(_)) = (checkpoint, &result) {
            self.request
                .record_explain_phase_failure(checkpoint, phase, completed_input);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::ExecutionSettings;
    use std::time::Instant;

    #[test]
    fn should_preserve_memory_admission_at_the_query_budget_boundary() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes: 1024,
                ..ExecutionSettings::default()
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
            ExecutionSettings {
                query_memory_budget_bytes: 1024,
                query_timeout_ms: 0,
                ..ExecutionSettings::default()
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
            ExecutionSettings {
                query_memory_budget_bytes: 1024,
                query_timeout_ms: 0,
                ..ExecutionSettings::default()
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

//! Execute a fitting plan or retry an eligible wire sort on the pinned source.

use super::{Cassie, CassieError, CassieSession, QueryExecutionControls, Value};
use crate::app::transport::portal::sorted::{self, PreparedPortalOutput, SortSpillOffer};

impl Cassie {
    pub(super) fn execute_bound_plan_with_feedback(
        &self,
        session: &CassieSession,
        physical: &std::sync::Arc<crate::planner::physical::PhysicalPlan>,
        parameters: (Vec<Value>, &[i32]),
        is_select: bool,
        scope: (
            &QueryExecutionControls,
            Option<&crate::app::FailureAuthority>,
            Option<SortSpillOffer>,
        ),
        columns: &mut Option<Vec<cassie_runtime::ColumnMeta>>,
    ) -> Result<PreparedPortalOutput, CassieError> {
        let (controls, authority, offer) = scope;
        let feedback = self.capture_query_feedback(
            is_select,
            session.database.as_deref(),
            &session.search_path(),
            physical,
            controls,
        );
        let fitting = || {
            self.run_physical_statement_for_operation(
                session,
                physical,
                parameters.0,
                parameters.1,
                (controls, authority),
            )
        };
        let fitting = || {
            if offer.is_some() {
                sorted::fitting_attempt(controls, physical.logical.order.len() == 2, fitting)
            } else {
                fitting()
            }
        };
        #[cfg(any(test, feature = "transport-test-hooks"))]
        let fit = crate::app::transport::portal::test_hooks::with_pressure(self, fitting);
        #[cfg(not(any(test, feature = "transport-test-hooks")))]
        let fit = fitting();
        let execution = match (fit, offer) {
            (Ok(result), _) => Ok(PreparedPortalOutput::Fitted(result)),
            (Err(error @ crate::executor::QueryError::SortRunWorkspaceRefused(_)), Some(offer)) => {
                let retry = || {
                    controls.check_interruption()?;
                    if !sorted::matches_pinned_source(self, physical)? {
                        return Err(CassieError::from(error));
                    }
                    #[cfg(any(test, feature = "transport-test-hooks"))]
                    crate::app::transport::portal::test_hooks::after_fitting_refusal(self);
                    sorted::stage(
                        self,
                        session,
                        physical,
                        controls,
                        columns.take().expect("validated wire output"),
                        offer,
                    )
                    .map(PreparedPortalOutput::Spilled)
                };
                retry()
            }
            (Err(error), _) => Err(CassieError::from(error)),
        };
        self.record_query_feedback(
            feedback,
            controls,
            execution.as_ref().map(PreparedPortalOutput::row_count),
            matches!(execution, Ok(PreparedPortalOutput::Spilled(_))),
        );
        execution
    }
}

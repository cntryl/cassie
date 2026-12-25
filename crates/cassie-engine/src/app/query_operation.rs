//! Explicit operation authority at SQL and executor boundaries.

use super::{Cassie, CassieSession};
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;
use std::sync::Arc;

impl Cassie {
    /// Runs the body of `procedure` with the values of a `CALL`.
    pub(crate) fn execute_procedure_body_for_operation(
        &self,
        session: &CassieSession,
        procedure: &crate::catalog::ProcedureMeta,
        params: Vec<crate::types::Value>,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        #[cfg(test)]
        super::query_prepared::authority_test_hooks::on_nested(self, session, scope.1);
        self.execute_text_for_operation(
            session,
            &procedure.body,
            params,
            ExecutionMode::SimpleQuery,
            scope,
            Some(procedure),
        )
    }

    pub(super) fn execute_physical_statement_with_parameter_oids_for_operation(
        &self,
        session: &CassieSession,
        physical: &Arc<crate::planner::physical::PhysicalPlan>,
        params: Vec<crate::types::Value>,
        parameter_type_oids: &[i32],
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        self.run_physical_statement_for_operation(
            session,
            physical,
            params,
            parameter_type_oids,
            scope,
        )
        .map_err(CassieError::from)
    }

    pub(super) fn run_physical_statement_for_operation(
        &self,
        session: &CassieSession,
        physical: &Arc<crate::planner::physical::PhysicalPlan>,
        params: Vec<crate::types::Value>,
        parameter_type_oids: &[i32],
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, crate::executor::QueryError> {
        let operation_session = session.with_operation_failure_authority(scope.1);
        crate::executor::run_with_session_parameter_oids_for_operation(
            self,
            Some(&operation_session),
            physical,
            params,
            parameter_type_oids,
            scope,
        )
    }
}

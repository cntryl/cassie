use super::{Cassie, CassieSession};
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

impl Cassie {
    #[doc(hidden)]
    pub fn run_deferred_schema_cleanup(&self) -> Result<(), CassieError> {
        if self.midge.defers_schema_cleanup() {
            // Markers staged by an open transaction are not durable, and durable
            // ones cannot be reclaimed through its private overlay.
            return Ok(());
        }
        // Read the generation before scanning: a marker committed during the scan
        // advances it, so a later check scans again.
        let Some(generation) = self.midge.schema_cleanup_check_generation() else {
            return Ok(());
        };
        let mut blocked = false;
        for cleanup in self.midge.pending_live_schema_cleanups()? {
            if self
                .runtime
                .has_active_schema_epoch_at_or_before(cleanup.blocked_by_epoch())
            {
                // Its epoch ends without a commit, so keep checking.
                blocked = true;
            } else {
                self.midge.complete_live_pending_schema_cleanup(&cleanup)?;
            }
        }
        if !blocked {
            self.midge.record_schema_cleanup_clean(generation);
        }
        Ok(())
    }

    pub(super) fn run_startup_schema_cleanup(&self) -> Result<(), CassieError> {
        if self.midge.defers_schema_cleanup() {
            return Ok(());
        }
        for cleanup in self.midge.pending_schema_cleanups()? {
            if self
                .runtime
                .has_active_schema_epoch_at_or_before(cleanup.blocked_by_epoch)
            {
                continue;
            }
            self.midge.complete_pending_schema_cleanup(&cleanup)?;
        }
        Ok(())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn begin_schema_epoch_guard_for_diagnostics(&self) -> crate::runtime::RunningQueryGuard {
        self.runtime.begin_running_query()
    }

    #[doc(hidden)]
    pub fn run_deferred_schema_cleanup_for_diagnostics(&self) -> Result<(), CassieError> {
        self.run_deferred_schema_cleanup()
    }

    #[doc(hidden)]
    pub fn compile_sql_physical_plan_for_diagnostics(
        &self,
        sql: &str,
    ) -> Result<std::sync::Arc<crate::planner::physical::PhysicalPlan>, CassieError> {
        let parsed = crate::sql::parser::parse_statement(sql)
            .map_err(|error| crate::app::sql_error(&error))?;
        self.compile_physical_plan(parsed, None, None)
    }

    #[doc(hidden)]
    pub fn execute_physical_plan_for_diagnostics(
        &self,
        session: &CassieSession,
        plan: &std::sync::Arc<crate::planner::physical::PhysicalPlan>,
    ) -> Result<QueryResult, CassieError> {
        let controls = self.runtime.query_controls(std::time::Instant::now());
        crate::executor::run_with_session_controls(self, Some(session), plan, Vec::new(), &controls)
            .map_err(CassieError::from)
    }
}

#[cfg(test)]
#[path = "schema_cleanup_skip_tests.rs"]
mod skip_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::Cassie;
    use crate::config::CassieRuntimeConfig;
    use cassie_storage::adapter::StorageOverlay;

    #[test]
    fn should_defer_startup_schema_cleanup_inside_an_active_ddl_scope() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        cassie.startup().unwrap();
        let overlay = Arc::new(parking_lot::Mutex::new(StorageOverlay::default()));
        let scope = cassie
            .midge
            .enter_transactional_ddl_scope("postgres", overlay, true)
            .unwrap();
        cassie
            .midge
            .defer_drop_view("public.staged_view", 0)
            .unwrap();
        let staged = cassie.midge.pending_schema_cleanups().unwrap();

        // Act
        cassie.run_startup_schema_cleanup().unwrap();
        let after = cassie.midge.pending_schema_cleanups().unwrap();
        drop(scope);

        // Assert
        assert_eq!(staged.len(), 1);
        assert_eq!(after, staged);
        assert_eq!(cassie.midge.pending_schema_cleanups().unwrap(), Vec::new());
    }
}

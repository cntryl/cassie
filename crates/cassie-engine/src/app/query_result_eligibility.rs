//! Which statements may replay another session's identical result.

use super::{Arc, Cassie, CassieSession};
use crate::executor::{plan_dependence_including_views, plan_uses_function_including_views};
use crate::planner::logical::LogicalPlan;
use crate::planner::physical::PhysicalPlan;
use crate::types::Value;
use cassie_sql::functions::is_clock_input;

const SESSION_MUTATING_FUNCTIONS: [&str; 2] = ["set_config", "pg_catalog.set_config"];
const STATEMENT_TEXT_FUNCTIONS: [&str; 2] = ["current_query", "pg_catalog.current_query"];

/// A plan's own reason to bypass the cache, memoized with the plan.
struct PlanBypass(Option<&'static str>);

impl Cassie {
    pub(super) fn execution_result_cache_bypass_reason(
        &self,
        session: &CassieSession,
        physical: &PhysicalPlan,
        parameters: &[Value],
    ) -> Option<&'static str> {
        if !self.runtime.execution_result_cache_enabled() {
            return Some("disabled");
        }
        if session.read_transaction_is_active() && !session.implicit_read_is_shareable() {
            return Some("active_transaction");
        }
        if parameters
            .iter()
            .any(|value| matches!(value, Value::String(text) if is_clock_input(text)))
        {
            return Some("clock_dependent_parameter");
        }
        let revision = self.catalog.binding_revision();
        if let Some(memo) = physical.result_cache_memo.get::<PlanBypass>(revision) {
            return memo.0;
        }
        let reason = self.plan_bypass_reason(&physical.logical);
        physical
            .result_cache_memo
            .set(revision, Arc::new(PlanBypass(reason)));
        reason
    }

    fn plan_bypass_reason(&self, plan: &LogicalPlan) -> Option<&'static str> {
        let uses = |name: &str| plan_uses_function_including_views(plan, name, &self.catalog);
        if let Some(reason) = plan_dependence_including_views(plan, &self.catalog) {
            return Some(reason);
        }
        if SESSION_MUTATING_FUNCTIONS.iter().any(|name| uses(name)) {
            return Some("session_mutating_function");
        }
        if STATEMENT_TEXT_FUNCTIONS.iter().any(|name| uses(name)) {
            return Some("statement_text_function");
        }
        if crate::sql::functions::SEQUENCE_FUNCTION_NAMES
            .iter()
            .any(|name| uses(name))
        {
            return Some("sequence_function");
        }
        self.catalog
            .list_functions()
            .iter()
            .any(|metadata| {
                metadata.volatility != crate::catalog::Volatility::Immutable && uses(&metadata.name)
            })
            .then_some("non_immutable_function")
    }
}

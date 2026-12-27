//! Which statements may replay another session's identical result.

use super::{Arc, Cassie, CassieSession};
use crate::app::StatementReadControls;
use crate::executor::{
    plan_dependence_including_views, plan_table_reads, plan_uses_function_including_views,
};
use crate::planner::logical::LogicalPlan;
use crate::planner::physical::PhysicalPlan;
use crate::types::Value;
use cassie_runtime::cache::ResultVersion;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_sql::functions::is_clock_input;

const SESSION_MUTATING_FUNCTIONS: [&str; 2] = ["set_config", "pg_catalog.set_config"];
const STATEMENT_TEXT_FUNCTIONS: [&str; 2] = ["current_query", "pg_catalog.current_query"];

/// How a statement's result may be shared through the result cache.
#[derive(Clone)]
pub(super) enum ResultSharing {
    /// The result is this statement's own.
    Bypass(&'static str),
    /// Until any row in the database changes.
    Database,
    /// Until a row of these tables, by storage relation id, changes.
    Tables(Arc<[u64]>),
}

impl ResultSharing {
    pub(super) const fn bypass_reason(&self) -> Option<&'static str> {
        match self {
            Self::Bypass(reason) => Some(reason),
            Self::Database | Self::Tables(_) => None,
        }
    }

    /// The version of the rows a statement holding `controls` reads. `epoch`
    /// is its database-wide version, for reads no table version covers.
    pub(super) fn version(
        &self,
        controls: &QueryExecutionControls,
        epoch: ResultVersion,
    ) -> ResultVersion {
        match self {
            Self::Tables(tables) if tables.is_empty() => Some(0),
            Self::Tables(tables) => controls
                .statement_read()
                .and_then(|read| read.table_version(tables)),
            Self::Bypass(_) | Self::Database => None,
        }
        .map_or(epoch, ResultVersion::Tables)
    }
}

impl Cassie {
    pub(super) fn execution_result_sharing(
        &self,
        session: &CassieSession,
        physical: &PhysicalPlan,
        parameters: &[Value],
    ) -> ResultSharing {
        if !self.runtime.execution_result_cache_enabled() {
            return ResultSharing::Bypass("disabled");
        }
        if session.read_transaction_is_active() && !session.implicit_read_is_shareable() {
            return ResultSharing::Bypass("active_transaction");
        }
        if parameters
            .iter()
            .any(|value| matches!(value, Value::String(text) if is_clock_input(text)))
        {
            return ResultSharing::Bypass("clock_dependent_parameter");
        }
        // The plan's own part of the answer follows from the catalog.
        let revision = self.catalog.binding_revision();
        if let Some(memo) = physical.result_cache_memo.get::<ResultSharing>(revision) {
            return ResultSharing::clone(&memo);
        }
        let database = session
            .database
            .as_deref()
            .unwrap_or(&self.default_database);
        let sharing = match self.plan_bypass_reason(&physical.logical) {
            Some(reason) => ResultSharing::Bypass(reason),
            None => plan_table_reads(&physical.logical, &self.catalog, database)
                .map_or(ResultSharing::Database, ResultSharing::Tables),
        };
        physical
            .result_cache_memo
            .set(revision, Arc::new(sharing.clone()));
        sharing
    }

    fn plan_bypass_reason(&self, plan: &LogicalPlan) -> Option<&'static str> {
        let uses = |name: &str| plan_uses_function_including_views(plan, name, &self.catalog);
        if let Some(reason) = plan_dependence_including_views(plan, &self.catalog) {
            return Some(reason);
        }
        if SESSION_MUTATING_FUNCTIONS.iter().any(|name| uses(name))
            || crate::sql::functions::advisory_function_names()
                .any(|name| uses(name) || uses(&format!("pg_catalog.{name}")))
        {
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

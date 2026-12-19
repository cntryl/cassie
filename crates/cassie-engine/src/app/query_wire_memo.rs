//! The pgwire output columns of a shared plan, derived once per binding.
//!
//! Deriving a statement's row description runs type inference over its whole
//! projection. A cached plan is executed many times under the same catalog
//! and session binding, so its columns are derived once and kept with it.

use crate::app::{Cassie, CassieSession};
use crate::planner::logical::LogicalPlan;
use cassie_planner::physical::PlanOutputMemo;
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;
use std::sync::Arc;

/// Everything outside the plan that the derived columns depend on.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct WireColumnsKey {
    /// The catalog binding revision the columns were derived under.
    pub(super) revision: u64,
    pub(super) database: String,
    pub(super) search_path: Vec<String>,
    pub(super) declared_oids: Vec<i32>,
}

struct WireColumns {
    key: WireColumnsKey,
    columns: Vec<ColumnMeta>,
}

/// Returns the plan's columns for `key`, deriving them when the memo holds
/// none for it. Without a key (columns that depend on session state the key
/// does not describe) they are derived every time. Failures are not kept.
pub(super) fn memoized_wire_columns(
    memo: &PlanOutputMemo,
    key: Option<WireColumnsKey>,
    derive: impl FnOnce() -> Result<Vec<ColumnMeta>, CassieError>,
) -> Result<Vec<ColumnMeta>, CassieError> {
    let Some(key) = key else {
        return derive();
    };
    if let Some(kept) = memo
        .get::<WireColumns>(key.revision)
        .filter(|kept| kept.key == key)
    {
        return Ok(kept.columns.clone());
    }
    let columns = derive()?;
    let revision = key.revision;
    memo.set(
        revision,
        Arc::new(WireColumns {
            key,
            columns: columns.clone(),
        }),
    );
    Ok(columns)
}

impl Cassie {
    /// The key for a plan's columns in this session, or `None` when they
    /// depend on the session's own user functions, which no key describes.
    pub(super) fn wire_columns_key(
        &self,
        logical: &LogicalPlan,
        session: &CassieSession,
        declared_oids: &[i32],
    ) -> Option<WireColumnsKey> {
        if crate::executor::plan_needs_user_functions(logical) {
            return None;
        }
        let revision = self.catalog.binding_revision();
        let context = self.binding_context_for_session(Some(session));
        Some(WireColumnsKey {
            revision,
            database: context.database,
            search_path: context.search_path,
            declared_oids: declared_oids.to_vec(),
        })
    }
}

#[cfg(test)]
thread_local! {
    static DERIVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts one derivation of a statement's pgwire columns on this thread.
#[cfg(test)]
pub(super) fn record_derivation() {
    DERIVATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn derivations() -> usize {
    DERIVATIONS.with(std::cell::Cell::get)
}

#[cfg(test)]
#[path = "query_wire_memo_tests.rs"]
mod tests;

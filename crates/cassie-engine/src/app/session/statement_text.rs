//! Immutable statement text belongs to one execution, never shared session state.
use super::CassieSession;
use crate::app::advisory_locks::StatementAdvisoryLocks;
use crate::app::publication_intent::StatementResources;
use crate::sql::ast::Expr;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct StatementText {
    sql: String,
    controls: QueryExecutionControls,
    _memory: QueryMemoryReservation,
    resources: Option<Arc<StatementResources>>,
    in_transaction: bool,
    advisory_locks: StatementAdvisoryLocks,
}

/// What a lock function needs from the statement that calls it.
pub(in crate::app) struct AdvisoryStatement<'a> {
    pub(in crate::app) controls: &'a QueryExecutionControls,
    pub(in crate::app) resources: &'a StatementResources,
    pub(in crate::app) in_transaction: bool,
    pub(in crate::app) locks: &'a StatementAdvisoryLocks,
}

#[cfg(test)]
std::thread_local! {
    static SCRATCH_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl CassieSession {
    #[cfg(test)]
    pub(crate) fn take_scratch_visits() -> usize {
        SCRATCH_VISITS.with(|visits| visits.replace(0))
    }

    #[cfg(test)]
    pub(crate) fn with_statement_text(
        &self,
        sql: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        self.with_statement(sql, controls, None)
    }

    /// The session as one statement sees it.
    pub(crate) fn with_statement(
        &self,
        sql: &str,
        controls: &QueryExecutionControls,
        resources: Option<&Arc<StatementResources>>,
    ) -> Result<Self, CassieError> {
        controls.check_interruption()?;
        crate::sql::parser::preflight_sql(sql).map_err(|error| crate::app::sql_error(&error))?;
        let memory = controls.reserve_query_memory(
            sql.len()
                .checked_add(self.user.len())
                .and_then(|bytes| bytes.checked_add(self.database.as_ref().map_or(0, String::len)))
                .and_then(|bytes| {
                    bytes.checked_add(
                        std::mem::size_of::<StatementText>() + 2 * std::mem::size_of::<usize>(),
                    )
                })
                .ok_or_else(|| CassieError::ResourceLimit("statement text size overflow".into()))?,
        )?;
        self.install_temporal_session(controls)?;
        let mut session = self.clone();
        session.statement_text = Some(Arc::new(StatementText {
            sql: sql.to_owned(),
            controls: controls.clone(),
            _memory: memory,
            resources: resources.map(Arc::clone),
            in_transaction: self.transaction.lock().status != super::SessionTransactionStatus::Idle,
            advisory_locks: StatementAdvisoryLocks::default(),
        }));
        Ok(session)
    }

    pub(crate) fn statement_execution_controls(&self) -> Option<&QueryExecutionControls> {
        self.statement_text.as_ref().map(|text| &text.controls)
    }

    pub(in crate::app) fn advisory_statement(&self) -> Result<AdvisoryStatement<'_>, CassieError> {
        self.statement_text
            .as_ref()
            .and_then(|text| {
                Some(AdvisoryStatement {
                    controls: &text.controls,
                    resources: text.resources.as_ref()?,
                    in_transaction: text.in_transaction,
                    locks: &text.advisory_locks,
                })
            })
            .ok_or_else(|| {
                CassieError::Unsupported("advisory locks need a SQL statement of a session".into())
            })
    }

    pub(crate) fn check_statement_interruption(&self) -> Result<(), CassieError> {
        self.statement_text
            .as_ref()
            .map_or(Ok(()), |text| text.controls.check_interruption())
    }

    pub(crate) fn statement_text(&self) -> Option<&str> {
        self.statement_text.as_ref().map(|text| text.sql.as_str())
    }

    // Admit evaluator copies before constructing Strings. Count all function
    // nodes so callers through stored SQL functions also have a scratch owner.
    pub(crate) fn statement_text_scratch(
        &self,
        expression: &Expr,
    ) -> Result<Option<QueryMemoryReservation>, CassieError> {
        self.reserve_statement_text_scratch(self.statement_function_count(expression))
    }

    pub(crate) fn statement_function_count(&self, expression: &Expr) -> usize {
        if self.statement_text.is_none() {
            return 0;
        }
        let mut count = 0_usize;
        expression.any_descendant_or_self(&mut |expr| {
            #[cfg(test)]
            SCRATCH_VISITS.with(|visits| visits.set(visits.get() + 1));
            if matches!(expr, Expr::Function(_)) {
                count = count.saturating_add(1);
            }
            false
        });
        count
    }

    pub(crate) fn reserve_statement_text_scratch(
        &self,
        count: usize,
    ) -> Result<Option<QueryMemoryReservation>, CassieError> {
        let Some(text) = &self.statement_text else {
            return Ok(None);
        };
        // Without a function node there is nothing to admit for this node.
        if count == 0 {
            return Ok(None);
        }
        text.controls.check_interruption()?;
        let bytes = text
            .sql
            .len()
            .checked_mul(count)
            .and_then(|bytes| bytes.checked_mul(4))
            .ok_or_else(|| CassieError::ResourceLimit("statement text scratch overflow".into()))?;
        text.controls.reserve_query_memory(bytes).map(Some)
    }
}

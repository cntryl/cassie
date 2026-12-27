//! `DO`: statements with `IF` and `EXCEPTION`, without variables or loops.

use super::{Cassie, CassieSession, QueryStatement};
use crate::sql::ast::{DoBlock, DoCondition, DoHandler, DoStep, SessionObjectStatement};
use crate::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, QueryResult};

/// No SQL statement can name this savepoint.
const SAVEPOINT: &str = "\0do";

struct DoRun<'a> {
    cassie: &'a Cassie,
    session: &'a CassieSession,
    mode: ExecutionMode,
    scope: (
        &'a QueryExecutionControls,
        Option<&'a super::FailureAuthority>,
    ),
}

impl Cassie {
    /// The result of a statement that takes no view of the catalog of its own: one
    /// that a quarantined database refuses, or `DO`.
    pub(super) fn early_statement_result(
        &self,
        session: &CassieSession,
        parsed: &crate::sql::ast::ParsedStatement,
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Option<Result<QueryResult, CassieError>> {
        let quarantined = self.quarantined_statement_result(session, &parsed.statement, scope.0);
        if quarantined.is_some() {
            return quarantined;
        }
        let QueryStatement::SessionObject(SessionObjectStatement::Do(block)) = &parsed.statement
        else {
            return None;
        };
        Some(
            self.ensure_statement_can_execute(session, parsed, scope.0)
                .and_then(|()| self.execute_do(session, block, mode, scope)),
        )
    }

    /// Runs the block in the open transaction, or in one of its own.
    fn execute_do(
        &self,
        session: &CassieSession,
        block: &DoBlock,
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let result = super::session_objects::command_result("DO", scope.0)?;
        let run = DoRun {
            cassie: self,
            session,
            mode,
            scope,
        };
        if session.is_transaction_active() {
            session.begin_implicit_block();
            run.block(block)?;
            return Ok(result);
        }
        session.begin_transaction_with_modes_for_operation(
            None,
            crate::sql::ast::TransactionModes::default(),
            scope.1,
        )?;
        let outcome = run
            .block(block)
            .and_then(|()| self.commit_transaction_with_controls(session, scope.0));
        if outcome.is_err() {
            session.rollback_for_operation(scope.1)?;
        }
        outcome.map(|()| result)
    }
}

impl DoRun<'_> {
    fn sql(&self, sql: &str) -> Result<QueryResult, CassieError> {
        self.cassie.execute_text_for_operation(
            self.session,
            sql,
            Vec::new(),
            self.mode,
            self.scope,
            None,
        )
    }

    fn holds(&self, condition: &str) -> Result<bool, CassieError> {
        let result = self.sql(&format!("SELECT CAST((\n{condition}\n) AS BOOLEAN)"))?;
        Ok(matches!(
            result.rows().first().and_then(|row| row.first()),
            Some(Value::Bool(true))
        ))
    }

    fn steps(&self, steps: &[DoStep]) -> Result<(), CassieError> {
        for step in steps {
            self.scope.0.check_interruption()?;
            match step {
                DoStep::Sql(sql) => {
                    self.sql(sql)?;
                }
                DoStep::Perform(query) => {
                    self.sql(&format!("SELECT {query}"))?;
                }
                DoStep::If {
                    branches,
                    otherwise,
                } => {
                    let mut chosen = otherwise;
                    for (condition, steps) in branches {
                        if self.holds(condition)? {
                            chosen = steps;
                            break;
                        }
                    }
                    self.steps(chosen)?;
                }
                DoStep::Block(block) => self.block(block)?,
            }
        }
        Ok(())
    }

    /// An error in a block with handlers undoes what the block did.
    fn block(&self, block: &DoBlock) -> Result<(), CassieError> {
        if block.handlers.is_empty() {
            return self.steps(&block.steps);
        }
        self.session.create_savepoint(SAVEPOINT)?;
        let Err(error) = self.steps(&block.steps) else {
            return self.session.release_savepoint(SAVEPOINT);
        };
        let Some(handler) = block
            .handlers
            .iter()
            .find(|handler| handles(handler, error.sql_state()))
        else {
            return Err(error);
        };
        self.session
            .rollback_to_savepoint_for_operation(SAVEPOINT, self.scope.1)?;
        self.session.release_savepoint(SAVEPOINT)?;
        self.steps(&handler.steps)
    }
}

fn handles(handler: &DoHandler, state: &str) -> bool {
    handler.conditions.iter().any(|condition| match condition {
        // As in PostgreSQL, OTHERS does not hold a cancel or a timeout back.
        DoCondition::Others => state != "57014",
        DoCondition::State(expected) => state == expected,
        DoCondition::Class(class) => state.starts_with(class.as_str()),
    })
}

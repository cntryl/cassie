//! Transaction-owned projection write mode (`cassie.projection_write_mode`).
//!
//! The declaration and its sticky effect history live with the transaction, not
//! the session settings map, so they cannot leak through a connection pool. One
//! authority is shared by the session and every detached statement fork of the
//! same transaction; a new transaction gets a fresh one.

use super::{CassieSession, SessionTransactionStatus};
use crate::sql::ast::QueryStatement;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;
use parking_lot::Mutex;

/// The only name of the transaction-local projection write mode parameter.
pub(crate) const PROJECTION_WRITE_MODE: &str = "cassie.projection_write_mode";

pub(crate) fn is_projection_write_mode(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(PROJECTION_WRITE_MODE)
}

/// The declared mode. It is a request, not a durability receipt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ProjectionWriteMode {
    #[default]
    Default,
    Replayable,
}

impl ProjectionWriteMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Replayable => "replayable",
        }
    }

    fn parse(value: &str) -> Result<Self, CassieError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "replayable" => Ok(Self::Replayable),
            "strict" => Err(CassieError::Unsupported(
                "strict durability is unavailable under Cassie's buffered WAL policy".to_owned(),
            )),
            _ => Err(CassieError::InvalidParameterValue(format!(
                "invalid value for parameter \"{PROJECTION_WRITE_MODE}\": \"{value}\"; \
                 expected default or replayable"
            ))),
        }
    }
}

#[derive(Debug, Default)]
struct AuthorityState {
    mode: ProjectionWriteMode,
    /// A write or separately published effect happened. A savepoint
    /// rollback neither clears it nor reopens the declaration window.
    effect_seen: bool,
}

/// Generation-bound owner of one transaction's projection write declaration.
#[derive(Debug, Default)]
pub(super) struct ProjectionWriteAuthority {
    state: Mutex<AuthorityState>,
}

impl ProjectionWriteAuthority {
    pub(super) fn mode(&self) -> ProjectionWriteMode {
        self.state.lock().mode
    }

    /// Restores a savepoint's declaration; effect history stays sticky.
    pub(super) fn restore_mode(&self, mode: ProjectionWriteMode) {
        self.state.lock().mode = mode;
    }

    pub(super) fn note_effect(&self) {
        self.state.lock().effect_seen = true;
    }

    fn declare(&self, mode: ProjectionWriteMode, staged_effects: bool) -> Result<(), CassieError> {
        let mut state = self.state.lock();
        if state.effect_seen || staged_effects {
            return Err(CassieError::Transaction {
                kind: TransactionErrorKind::InvalidState,
                message: format!(
                    "parameter \"{PROJECTION_WRITE_MODE}\" must be set before the first write \
                     in the transaction"
                ),
            });
        }
        state.mode = mode;
        Ok(())
    }
}

fn transaction_only() -> CassieError {
    CassieError::Unsupported(format!(
        "parameter \"{PROJECTION_WRITE_MODE}\" can only be changed with SET LOCAL inside a \
         transaction block"
    ))
}

impl CassieSession {
    /// The declared mode; `default` outside a transaction.
    pub(crate) fn projection_write_mode(&self) -> ProjectionWriteMode {
        let transaction = self.transaction.lock();
        if transaction.status == SessionTransactionStatus::Idle {
            ProjectionWriteMode::Default
        } else {
            transaction.projection_write.mode()
        }
    }

    /// `SET LOCAL cassie.projection_write_mode`; `None` is `DEFAULT`.
    ///
    /// # Errors
    ///
    /// `25P01` outside an explicit transaction block, `25P02` in a failed
    /// block, `22023` for an unknown value, `0A000` for strict mode and `25000`
    /// after the first write or separately published effect of the transaction.
    pub(crate) fn set_projection_write_mode(&self, value: Option<&str>) -> Result<(), CassieError> {
        self.with_owned_setting_transaction(|transaction| {
            match transaction.status {
                SessionTransactionStatus::InTransaction if !transaction.implicit => {}
                SessionTransactionStatus::Failed => return Err(CassieError::failed_transaction()),
                _ => {
                    return Err(CassieError::Transaction {
                        kind: TransactionErrorKind::NoActiveTransaction,
                        message: format!(
                        "SET LOCAL \"{PROJECTION_WRITE_MODE}\" requires an explicit transaction \
                         block"
                    ),
                    });
                }
            }
            let mode =
                value.map_or(Ok(ProjectionWriteMode::Default), ProjectionWriteMode::parse)?;
            let staged_effects = transaction.sealed_for_commit
                || !transaction.writes.is_empty()
                || transaction.catalog_overlay.is_some()
                || !transaction.conflict_intents.is_empty();
            transaction.projection_write.declare(mode, staged_effects)
        })
    }

    /// Rejects every way of changing the mode other than `SET LOCAL`.
    pub(crate) fn reject_projection_write_mode_change(name: &str) -> Result<(), CassieError> {
        if is_projection_write_mode(name) {
            return Err(transaction_only());
        }
        Ok(())
    }

    /// Closes the declaration window for every fork of this transaction.
    pub(crate) fn note_projection_effect(&self) {
        let transaction = self.transaction.lock();
        if self.ensure_operation_current_locked(&transaction).is_ok() {
            transaction.projection_write.note_effect();
        }
    }

    /// Closes the declaration window when a statement can write. Read paths
    /// record sequence effects separately when admitting the cursor update.
    pub(crate) fn note_statement_projection_effect(
        &self,
        statement: &QueryStatement,
    ) -> Result<(), CassieError> {
        if matches!(
            statement,
            QueryStatement::Select(_)
                | QueryStatement::Show(_)
                | QueryStatement::Set(_)
                | QueryStatement::Transaction(_)
        ) {
            return Ok(());
        }
        let transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        transaction.projection_write.note_effect();
        Ok(())
    }
}

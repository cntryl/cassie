//! Deferred operation authority follows a wire command through worker/output.

use super::{Arc, CassieSession, FailureAuthority, SessionTransactionStatus};

impl FailureAuthority {
    #[doc(hidden)]
    #[must_use]
    pub fn capture_for_operation(session: &CassieSession) -> Self {
        Self::capture_for_operation_with_contention(session, || {})
    }

    pub(crate) fn capture_for_operation_with_contention(
        session: &CassieSession,
        on_contention: impl FnOnce(),
    ) -> Self {
        let Some(authority) = session
            .operation_failure_authority
            .as_ref()
            .filter(|authority| authority.matches_root(session))
        else {
            if let Some(authority) = session.operation_failure_authority.as_ref() {
                // A detached fork carries its actual root's lineage; its
                // private transaction mutex must never become a new root.
                return authority.clone();
            }
            return Self::capture_with_contention(session, on_contention);
        };
        let transaction = if let Some(transaction) = session.transaction.try_lock() {
            transaction
        } else {
            on_contention();
            session.transaction.lock()
        };
        let mut owner = authority.owner.lock();
        if !owner.captured && !owner.admission_rejected {
            let current = super::FailureAuthorityIdentity::from_transaction(&transaction);
            let captured = owner
                .expected_portal
                .take()
                .filter(|expected| {
                    expected.transaction != current.transaction
                        || expected.generation != current.generation
                })
                .unwrap_or(current);
            owner.identity = captured
                .transaction
                .map(|identity| (identity, captured.rollback_epoch));
            owner.generation = captured.generation;
            owner.captured = true;
        }
        drop(owner);
        drop(transaction);
        authority.clone()
    }

    pub(crate) fn rollback_if_current(&self, session: &CassieSession) -> bool {
        if !self.matches_root(session) {
            return false;
        }
        let transaction = session.transaction.lock();
        let mut owner = self.owner.lock();
        let expected = match transaction.status {
            SessionTransactionStatus::Idle => None,
            SessionTransactionStatus::InTransaction | SessionTransactionStatus::Failed => {
                Some((transaction.unique_owner_id, transaction.rollback_epoch))
            }
        };
        if !owner.captured
            || owner.admission_rejected
            || owner.identity != expected
            || owner.generation != transaction.generation
            || !transaction.may_be_failed_by_current_thread()
        {
            return false;
        }
        owner.retired_generation = Some(transaction.generation);
        drop(owner);
        session.rollback_transaction_locked(transaction);
        true
    }
}

impl CassieSession {
    pub(crate) fn with_schema_attachment_guard<T>(
        &self,
        attach: impl FnOnce() -> Result<T, cassie_runtime::CassieError>,
    ) -> Result<T, cassie_runtime::CassieError> {
        if !self.owns_transaction_lifecycle {
            return attach();
        }
        let transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        attach()
    }
    #[doc(hidden)]
    pub fn try_with_current_operation_owner<T>(
        &self,
        publish: impl FnOnce(super::FailureAuthorityIdentity) -> T,
    ) -> Result<T, cassie_runtime::CassieError> {
        let transaction = self
            .transaction
            .try_lock()
            .ok_or_else(super::sequence_effect::changed)?;
        self.ensure_operation_current_locked(&transaction)?;
        if self.operation_failure_authority.is_none() || transaction.sealed_for_commit {
            return Err(super::sequence_effect::changed());
        }
        Ok(publish(super::FailureAuthorityIdentity::from_transaction(
            &transaction,
        )))
    }

    /// A registry claim shares the session lock with transaction retirement.
    /// The caller must release it before waiting for a different owner.
    pub(crate) fn with_row_admission_owner<T>(
        &self,
        expected: Option<super::FailureAuthorityIdentity>,
        controls: &cassie_runtime::controls::QueryExecutionControls,
        claim: impl FnOnce(super::FailureAuthorityIdentity) -> Result<T, cassie_runtime::CassieError>,
    ) -> Result<T, cassie_runtime::CassieError> {
        let transaction = loop {
            controls.check_interruption()?;
            if let Some(transaction) = self
                .transaction
                .try_lock_for(std::time::Duration::from_millis(2))
            {
                break transaction;
            }
        };
        self.ensure_operation_current_locked(&transaction)?;
        let current = super::FailureAuthorityIdentity::from_transaction(&transaction);
        if transaction.sealed_for_commit || expected.is_some_and(|owner| owner != current) {
            return Err(super::sequence_effect::changed());
        }
        let result = claim(current);
        drop(transaction);
        result
    }

    #[doc(hidden)]
    pub fn try_with_retired_operation_owner(
        &self,
        cleanup: impl FnOnce(super::FailureAuthorityIdentity),
    ) -> bool {
        let Some(authority) = self
            .operation_failure_authority
            .as_ref()
            .filter(|authority| authority.matches_root(self))
        else {
            return false;
        };
        let Some(transaction) = self.transaction.try_lock() else {
            return false;
        };
        let Some(owner) = authority.identity() else {
            return false;
        };
        let current = super::FailureAuthorityIdentity::from_transaction(&transaction);
        let retired = current.transaction.is_none()
            || current.transaction != owner.transaction
            || current.generation != owner.generation;
        if retired {
            cleanup(owner);
        }
        retired
    }

    /// Root mutation and ownership validation share this transaction lock.
    pub(super) fn ensure_operation_current_locked(
        &self,
        transaction: &super::SessionTransactionState,
    ) -> Result<(), cassie_runtime::CassieError> {
        self.ensure_given_operation_current_locked(transaction, None)
    }

    /// Whether this session's operation still owns the current transaction.
    #[doc(hidden)]
    #[must_use]
    pub fn operation_is_current(&self) -> bool {
        let transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction).is_ok()
    }

    /// Whether no worker holds the transaction now. A step that only reads or
    /// replaces the in-memory transaction state can then run without a worker
    /// of its own: no storage work happens under this lock.
    #[doc(hidden)]
    #[must_use]
    pub fn transaction_is_uncontended(&self) -> bool {
        self.transaction.try_lock().is_some()
    }

    pub(super) fn ensure_given_operation_current_locked(
        &self,
        transaction: &super::SessionTransactionState,
        authority: Option<&FailureAuthority>,
    ) -> Result<(), cassie_runtime::CassieError> {
        if !self.owns_transaction_lifecycle {
            return Ok(());
        }
        let Some(authority) = authority.or(self.operation_failure_authority.as_ref()) else {
            return Ok(());
        };
        let owner = authority.owner.lock();
        let expected = match transaction.status {
            SessionTransactionStatus::Idle => None,
            SessionTransactionStatus::InTransaction | SessionTransactionStatus::Failed => {
                Some((transaction.unique_owner_id, transaction.rollback_epoch))
            }
        };
        if !authority.matches_root(self)
            || !owner.captured
            || owner.admission_rejected
            || owner.identity != expected
            || owner.generation != transaction.generation
        {
            return Err(super::sequence_effect::changed());
        }
        Ok(())
    }

    pub(super) fn ensure_begin_operation_current_locked(
        &self,
        transaction: &super::SessionTransactionState,
        authority: Option<&FailureAuthority>,
    ) -> Result<(), cassie_runtime::CassieError> {
        let Some(authority) = authority.or(self.operation_failure_authority.as_ref()) else {
            return Ok(());
        };
        let owner = authority.owner.lock();
        if let Some(expected) = owner.expected_portal {
            let current = super::FailureAuthorityIdentity::from_transaction(transaction);
            let own_chain = owner.captured
                && owner.retired_generation == Some(current.generation)
                && owner.generation == current.generation
                && current.transaction.is_none();
            if !own_chain
                && (expected.transaction != current.transaction
                    || expected.generation != current.generation)
            {
                return Err(super::sequence_effect::changed());
            }
        }
        let may_start = authority.matches_root(self)
            && !owner.admission_rejected
            && transaction.status == SessionTransactionStatus::Idle
            && (!owner.captured
                || owner.retired_generation == Some(transaction.generation)
                    && owner.generation == transaction.generation);
        drop(owner);
        if may_start {
            Ok(())
        } else {
            self.ensure_given_operation_current_locked(transaction, Some(authority))
        }
    }

    pub(super) fn note_owned_retirement_locked(
        &self,
        transaction: &super::SessionTransactionState,
    ) {
        if let Some(authority) = self
            .operation_failure_authority
            .as_ref()
            .filter(|authority| authority.matches_root(self))
        {
            let mut owner = authority.owner.lock();
            if owner.captured
                && owner.identity == Some((transaction.unique_owner_id, transaction.rollback_epoch))
                && owner.generation == transaction.generation
            {
                owner.retired_generation = Some(transaction.generation);
            }
        }
    }

    pub(crate) fn rollback_for_operation(
        &self,
        authority: Option<&FailureAuthority>,
    ) -> Result<(), cassie_runtime::CassieError> {
        if let Some(authority) = authority.or(self.operation_failure_authority.as_ref()) {
            if !authority.rollback_if_current(self) {
                return Err(super::sequence_effect::changed());
            }
        } else {
            self.rollback_transaction();
        }
        Ok(())
    }

    /// Exact wire-ID cleanup deliberately uses the current connection namespace.
    #[doc(hidden)]
    #[must_use]
    pub fn without_operation_failure_authority(&self) -> Self {
        let mut cleanup = self.clone();
        cleanup.operation_failure_authority = None;
        cleanup
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_new_wire_operation(&self) -> Self {
        let mut operation = self.clone();
        operation.operation_failure_authority = Some(FailureAuthority {
            root: Arc::downgrade(&self.transaction),
            owner: Arc::default(),
        });
        operation
    }

    #[doc(hidden)]
    pub fn expect_portal_owner(&self, identity: super::FailureAuthorityIdentity) {
        if let Some(authority) = self.operation_failure_authority.as_ref() {
            authority.owner.lock().expected_portal = Some(identity);
        }
    }

    #[doc(hidden)]
    pub fn ensure_admitted_operation_owner(
        authority: &FailureAuthority,
    ) -> Result<(), cassie_runtime::CassieError> {
        let root = authority
            .root
            .upgrade()
            .ok_or_else(super::sequence_effect::changed)?;
        let transaction = root.lock();
        let owner = authority.owner.lock();
        let current = super::FailureAuthorityIdentity::from_transaction(&transaction);
        if !owner.captured
            || owner.admission_rejected
            || owner.generation != current.generation
            || owner.identity
                != current
                    .transaction
                    .map(|identity| (identity, current.rollback_epoch))
        {
            return Err(super::sequence_effect::changed());
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn try_with_current_portal_lifetime(
        &self,
        inspect: impl FnOnce(super::FailureAuthorityIdentity),
    ) {
        if !self.owns_transaction_lifecycle {
            return;
        }
        if let Some(transaction) = self.transaction.try_lock() {
            inspect(super::FailureAuthorityIdentity::from_transaction(
                &transaction,
            ));
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn operation_failure_authority(&self) -> Option<&FailureAuthority> {
        self.operation_failure_authority.as_ref()
    }

    #[doc(hidden)]
    pub fn reject_operation_admission(&self) {
        if let Some(authority) = self.operation_failure_authority.as_ref() {
            let mut owner = authority.owner.lock();
            if !owner.captured {
                owner.admission_rejected = true;
            }
        }
    }

    #[doc(hidden)]
    pub fn note_operation_worker_started(&self) {
        if let Some(authority) = self.operation_failure_authority.as_ref() {
            authority.owner.lock().worker_started = true;
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn may_capture_protocol_owner(&self) -> bool {
        self.operation_failure_authority
            .as_ref()
            .is_some_and(|authority| {
                let owner = authority.owner.lock();
                !owner.admission_rejected && (!owner.worker_started || owner.captured)
            })
    }

    #[doc(hidden)]
    #[must_use]
    pub fn operation_was_rejected(&self) -> bool {
        self.operation_failure_authority
            .as_ref()
            .is_some_and(|authority| authority.owner.lock().admission_rejected)
    }

    #[doc(hidden)]
    pub fn fail_operation_transaction(&self) {
        let Some(authority) = self
            .operation_failure_authority
            .as_ref()
            .filter(|authority| authority.matches_root(self))
        else {
            return;
        };
        // A rejected operation has never captured an owner. It cannot retire
        // an implicit transaction or wait for the root's transaction mutex.
        {
            let owner = authority.owner.lock();
            if !owner.captured || owner.admission_rejected {
                return;
            }
        }
        let mut transaction = self.transaction.lock();
        let owner = authority.owner.lock();
        if !owner.captured
            || owner.admission_rejected
            || owner.identity != Some((transaction.unique_owner_id, transaction.rollback_epoch))
        {
            return;
        }
        drop(owner);
        if transaction.implicit && transaction.may_be_failed_by_current_thread() {
            self.rollback_transaction_locked(transaction);
        } else {
            transaction.fail_or_defer();
            if transaction.status == super::SessionTransactionStatus::Failed {
                self.release_failed_claims(&transaction);
            }
        }
    }

    /// Test witness for the superseded generation-only cleanup guard.
    #[cfg(test)]
    pub(crate) fn try_with_owned_idle_transaction(&self, cleanup: impl FnOnce()) {
        let Some(authority) = self
            .operation_failure_authority
            .as_ref()
            .filter(|authority| authority.matches_root(self))
        else {
            return;
        };
        let Some(transaction) = self.transaction.try_lock() else {
            return;
        };
        let owner = authority.owner.lock();
        if owner.captured
            && !owner.admission_rejected
            && owner.generation == transaction.generation
            && transaction.status == SessionTransactionStatus::Idle
        {
            cleanup();
        }
    }
}

//! Session-level `SET`/`RESET` results made inside a transaction.
//!
//! `SET LOCAL` restoration at COMMIT must not undo a later or earlier
//! session-level write of the same setting, so the transaction remembers the
//! last such write per setting (`None` means the setting is back to its
//! default) and savepoints restore that record on `ROLLBACK TO`.

use std::collections::BTreeMap;

use super::search_path::SEARCH_PATH;
use super::{CassieSession, SessionTransactionState, SessionTransactionStatus};
use cassie_runtime::CassieError;

#[derive(Debug, Clone, Default)]
pub(super) struct SessionWrites {
    pub(super) settings: BTreeMap<String, Option<String>>,
    pub(super) search_path: Option<Vec<String>>,
}

impl SessionTransactionState {
    /// Runs a `SET LOCAL` write and marks the setting for restoration. Outside
    /// a transaction the write has no effect.
    pub(super) fn apply_local_write(
        &mut self,
        name: &str,
        write: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        if self.status != SessionTransactionStatus::InTransaction {
            return Ok(());
        }
        let name = name.trim().to_ascii_lowercase();
        if !self.local_settings.contains(&name) {
            self.local_settings.push(name);
        }
        write()
    }
}

impl CassieSession {
    /// Runs a session-level setting write and, inside a transaction, records
    /// the stored result of every setting in `names`.
    pub(super) fn apply_session_write<T>(
        &self,
        names: &[&str],
        write: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        self.with_owned_setting_transaction(|transaction| {
            let value = write()?;
            // Statement forks keep private settings, so the record stays with
            // the fork's own transaction, as for `SET LOCAL`.
            if self.owns_transaction_lifecycle {
                self.record_session_write_locked(transaction, names);
            } else if transaction.status == SessionTransactionStatus::InTransaction {
                self.record_session_write_locked(&mut self.transaction.lock(), names);
            }
            Ok(value)
        })
    }

    fn record_session_write_locked(
        &self,
        transaction: &mut SessionTransactionState,
        names: &[&str],
    ) {
        if transaction.status != SessionTransactionStatus::InTransaction {
            return;
        }
        let settings = self.settings.lock();
        for name in names {
            let Some((canonical, stored)) = settings.stored_entry(name) else {
                continue;
            };
            let writes = &mut transaction.session_writes;
            if canonical == SEARCH_PATH {
                writes.search_path = Some(self.search_path.lock().clone());
            }
            writes.settings.insert(canonical.to_owned(), stored);
        }
    }
}

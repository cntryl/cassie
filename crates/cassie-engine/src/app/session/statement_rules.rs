//! The unique rules a statement has resolved for the tables it writes.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{CassieSession, Mutex};
use crate::app::unique_rules::UniqueRules;
use cassie_runtime::CassieError;

/// Rules by table, with the catalog version they were resolved from.
#[derive(Debug, Default)]
pub(super) struct StatementRules(Mutex<BTreeMap<String, (u64, Arc<UniqueRules>)>>);

impl CassieSession {
    /// Resolves the rules of `collection` once per statement. Only a
    /// statement's own fork remembers them: other writers can change what a
    /// longer-lived session has seen.
    pub(crate) fn unique_rules_of_statement(
        &self,
        collection: &str,
        catalog_version: u64,
        resolve: impl FnOnce() -> Result<Arc<UniqueRules>, CassieError>,
    ) -> Result<Arc<UniqueRules>, CassieError> {
        let Some(known) = &self.statement_rules else {
            return resolve();
        };
        if let Some((version, rules)) = known.0.lock().get(collection) {
            if *version == catalog_version {
                return Ok(Arc::clone(rules));
            }
        }
        let rules = resolve()?;
        known
            .0
            .lock()
            .insert(collection.to_owned(), (catalog_version, Arc::clone(&rules)));
        Ok(rules)
    }

    /// This session with rules of its own to remember. The caller holds the
    /// write gates of the tables until it drops the session.
    pub(crate) fn remembering_unique_rules(&self) -> Self {
        let mut session = self.clone();
        session.statement_rules = Some(Arc::default());
        session
    }

    /// Forgets the resolved rules after a wait let other writers in.
    pub(crate) fn forget_unique_rules(&self) {
        if let Some(known) = &self.statement_rules {
            known.0.lock().clear();
        }
    }
}

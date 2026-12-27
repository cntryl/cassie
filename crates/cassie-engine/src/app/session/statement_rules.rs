//! What a statement's own fork remembers while it runs: the unique rules of the
//! tables it writes, and the rows its referential actions change.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::{CassieSession, Mutex};
use crate::app::documents::WriteDefinition;
use crate::app::unique_rules::UniqueRules;
use crate::catalog::Catalog;
use cassie_runtime::CassieError;

type VersionedDefinition = (Catalog, u64, Arc<WriteDefinition>);

#[derive(Debug, Default)]
pub(super) struct StatementRules {
    /// Rules by table, with the catalog version they were resolved from.
    unique: Mutex<BTreeMap<String, (u64, Arc<UniqueRules>)>>,
    definitions: Mutex<BTreeMap<String, VersionedDefinition>>,
    /// Ids, by table, of the rows that a referential action changed.
    cascaded: Mutex<BTreeMap<String, BTreeSet<String>>>,
}

impl CassieSession {
    /// The fork may use a private catalog with the same numeric revision as
    /// the published catalog. Check both the owner and the revision.
    pub(in crate::app) fn write_definition_of_statement(
        &self,
        catalog: &Catalog,
        collection: &str,
    ) -> Arc<WriteDefinition> {
        let Some(known) = &self.statement_rules else {
            return Arc::new(WriteDefinition::read(catalog, collection));
        };
        let revision = catalog.binding_revision();
        if let Some((owner, version, definition)) = known.definitions.lock().get(collection) {
            if *version == revision && owner.shares_state_with(catalog) {
                return Arc::clone(definition);
            }
        }
        let definition = Arc::new(WriteDefinition::read(catalog, collection));
        known.definitions.lock().insert(
            collection.to_owned(),
            (catalog.clone(), revision, Arc::clone(&definition)),
        );
        definition
    }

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
        if let Some((version, rules)) = known.unique.lock().get(collection) {
            if *version == catalog_version {
                return Ok(Arc::clone(rules));
            }
        }
        let rules = resolve()?;
        known
            .unique
            .lock()
            .insert(collection.to_owned(), (catalog_version, Arc::clone(&rules)));
        Ok(rules)
    }

    /// Remembers that a referential action of this statement changed row `id`,
    /// so that the statement claims the row before it publishes.
    pub(crate) fn record_cascaded_row(&self, collection: &str, id: &str) {
        if let Some(known) = &self.statement_rules {
            let mut cascaded = known.cascaded.lock();
            cascaded
                .entry(collection.to_owned())
                .or_default()
                .insert(id.to_owned());
        }
    }

    /// The rows recorded by [`Self::record_cascaded_row`], by table.
    pub(crate) fn take_cascaded_rows(&self) -> BTreeMap<String, BTreeSet<String>> {
        self.statement_rules
            .as_ref()
            .map_or_else(BTreeMap::new, |known| {
                std::mem::take(&mut *known.cascaded.lock())
            })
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
            known.unique.lock().clear();
            known.definitions.lock().clear();
        }
    }
}

//! Proves FOREIGN KEY references through the parent's unique key.
//!
//! The referential scan reads the latest committed rows of the referenced
//! table plus the session's staged changes. A unique rule on the referenced
//! column answers the same question with one lookup.

use std::sync::Arc;

use super::unique_rules::UniqueRules;
use super::{Cassie, CassieSession};
use cassie_runtime::CassieError;
use std::collections::BTreeMap;

/// Exact reference lookups for one validation. Each referenced table resolves
/// its rules once.
pub(super) struct ReferenceLookups<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    rules: BTreeMap<&'a str, Arc<UniqueRules>>,
}

impl<'a> ReferenceLookups<'a> {
    pub(super) fn new(cassie: &'a Cassie, session: Option<&'a CassieSession>) -> Self {
        Self {
            cassie,
            session,
            rules: BTreeMap::new(),
        }
    }

    /// Whether `table` holds `values`, already in the stored form of `columns`.
    /// `None` when no unique rule can answer, so the caller scans.
    pub(super) fn holds(
        &mut self,
        table: &'a str,
        columns: &[String],
        values: &[serde_json::Value],
    ) -> Result<Option<bool>, CassieError> {
        let rules = match self.rules.entry(table) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(self.cassie.unique_rules(self.session, table)?)
            }
        };
        let rule = rules.iter().find(|rule| match columns {
            [column] => rule.compares_plain_column(column),
            _ => rule.compares_columns(columns),
        });
        let Some(rule) = rule else {
            return Ok(None);
        };
        let candidate = serde_json::Value::Object(
            columns
                .iter()
                .cloned()
                .zip(values.iter().cloned())
                .collect(),
        );
        let Some(key) = rule.key_of(&candidate)? else {
            return Ok(None);
        };
        self.cassie
            .unique_key_owner(self.session, table, rule, &key, None)
            .map(|owner| Some(owner.is_some()))
    }
}

#[cfg(test)]
#[path = "foreign_key_lookup_tests.rs"]
mod foreign_key_lookup_tests;

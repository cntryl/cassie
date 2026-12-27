//! Proves FOREIGN KEY references through the parent's unique key.
//!
//! The referential scan reads the latest committed rows of the referenced
//! table plus the session's staged changes. A unique rule on the referenced
//! columns answers the same question with one lookup.

use std::sync::Arc;

use super::unique_rules::UniqueRules;
use super::{Cassie, CassieSession};
use crate::midge::adapter::PublicationControlScope;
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
        let controls = PublicationControlScope::current_query_controls().or_else(|| {
            self.session
                .and_then(CassieSession::statement_execution_controls)
                .cloned()
        });
        if let Some(controls) = &controls {
            controls.check_interruption()?;
        }
        if columns.len() != values.len() || columns.is_empty() {
            return Ok(None);
        }
        let rules = match self.rules.entry(table) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(self.cassie.unique_rules(self.session, table)?)
            }
        };
        let rule = rules.iter().find(|rule| rule.proves_reference(columns));
        let Some(rule) = rule else {
            return Ok(None);
        };
        // The unique key builder reads fields in index order and applies the
        // stored key format, including exact JSONB. Match by column name here.
        let _candidate_memory = controls
            .as_ref()
            .map(|controls| {
                use cassie_runtime::accounted::json;
                use cassie_runtime::memory::retained::add;
                let mut bytes = json::retained_map_bytes(columns.len())?;
                for (column, value) in columns.iter().zip(values) {
                    bytes = add(add(bytes, column.len())?, json::retained_bytes(value)?)?;
                }
                controls.reserve_query_memory(bytes)
            })
            .transpose()?;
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

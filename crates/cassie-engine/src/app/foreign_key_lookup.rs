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
use std::cell::Cell;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default)]
struct Work {
    probes: usize,
    scans: usize,
    decoded: usize,
    retained: usize,
}

thread_local! {
    static ACTIVE_WORK: Cell<Option<Work>> = const { Cell::new(None) };
}

struct RestoreWork(Option<Work>);

impl Drop for RestoreWork {
    fn drop(&mut self) {
        ACTIVE_WORK.with(|slot| slot.set(self.0));
    }
}

impl Cassie {
    /// Synchronous preflight only. Returns probes, parent scans, decoded
    /// parent rows and peak bytes retained by the distinct reference set.
    #[doc(hidden)]
    pub fn observe_foreign_key_work<T>(run: impl FnOnce() -> T) -> (T, [usize; 4]) {
        let _restore = RestoreWork(ACTIVE_WORK.with(|slot| slot.replace(Some(Work::default()))));
        let result = run();
        let work = ACTIVE_WORK
            .with(Cell::get)
            .expect("active reference observation");
        (
            result,
            [work.probes, work.scans, work.decoded, work.retained],
        )
    }
}

fn record(update: impl FnOnce(&mut Work)) {
    ACTIVE_WORK.with(|slot| {
        if let Some(mut work) = slot.get() {
            update(&mut work);
            slot.set(Some(work));
        }
    });
}

pub(super) fn record_scan() {
    record(|work| work.scans += 1);
}

pub(super) fn record_row() {
    record(|work| work.decoded += 1);
}

pub(super) fn record_retained(bytes: usize) {
    record(|work| work.retained = work.retained.max(bytes));
}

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
        record(|work| work.probes += 1);
        self.cassie
            .unique_key_owner(self.session, table, rule, &key, None)
            .map(|owner| Some(owner.is_some()))
    }
}

#[cfg(test)]
#[path = "foreign_key_lookup_tests.rs"]
mod foreign_key_lookup_tests;
